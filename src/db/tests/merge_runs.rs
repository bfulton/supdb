/// The merge of a block's piece runs answers what the sort it replaced
/// answered, on runs that share keys, keys longer than sixteen bytes
/// that agree on their first sixteen, and keys that end in zero bytes,
/// where the leading words alone cannot tell two keys apart.
#[test]
fn a_merge_of_sorted_runs_orders_as_the_sort_did() {
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut pool: Vec<Vec<u8>> = Vec::new();
    for _ in 0..400 {
        let mut k = vec![b'k'; 16];
        k[..8].copy_from_slice(&next().to_be_bytes());
        match next() % 4 {
            0 => k.truncate(1 + (next() % 15) as usize),
            1 => k.extend_from_slice(&next().to_be_bytes()[..1 + (next() % 8) as usize]),
            _ => {}
        }
        pool.push(k.clone());
        // A twin: equal first sixteen bytes, or a zero byte past the end.
        let mut twin = k.clone();
        if twin.len() >= 16 {
            twin.push((next() % 3) as u8);
        } else {
            twin.push(0);
        }
        pool.push(twin);
    }
    for round in 0..200 {
        let pieces = 1 + (next() % 9) as usize;
        let mut held: Vec<(&[u8], usize, usize, u32)> = Vec::new();
        let mut pre = Vec::new();
        let mut runs = Vec::new();
        for j in (0..pieces).rev() {
            let mut keys: Vec<&[u8]> = pool
                .iter()
                .filter(|_| next() % 3 == 0)
                .map(|k| k.as_slice())
                .collect();
            keys.sort();
            keys.dedup();
            let start = held.len();
            for (r, k) in keys.into_iter().enumerate() {
                pre.push(super::key_prefix(k));
                held.push((k, j, r, round));
            }
            if held.len() > start {
                runs.push((start, held.len()));
            }
        }
        let mut want = held.clone();
        want.sort_by(|x, y| x.0.cmp(y.0).then(x.1.cmp(&y.1)));
        assert_eq!(
            super::merge_runs(&held, &pre, &mut runs),
            want,
            "round {round}"
        );
    }
}
