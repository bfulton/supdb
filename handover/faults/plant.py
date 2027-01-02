"""plant.py TREE FAULTS.py: plants every fault of FAULTS (a list F of (number, file, old, new)) in TREE behind a switch that the
environment variable ZZ_MUT turns on, so that one build holds them all. `old` has to stand once in the file; in `new`, ZZ(n) is the switch.
A number that is None is a second edit of the fault above it, whose switch it writes
out itself. With no variable, or 0, the tree is as it was. Prints what does not apply and exits 1 on any."""
import re, sys, pathlib, runpy
tree = pathlib.Path(sys.argv[1]); F = runpy.run_path(sys.argv[2])['F']
bad = 0; seen = set()
for num, file, old, new in F:
    p = tree / file; s = p.read_text(); n = s.count(old)
    if n != 1: print(num, file, n, 'occurrences'); bad += 1; continue
    if num is None: p.write_text(s.replace(old, new)); continue
    if num in seen: print(num, 'twice'); bad += 1
    seen.add(num)
    if 'ZZ(%s)' % num not in new: print(num, 'has no switch'); bad += 1; continue
    p.write_text(s.replace(old, new.replace('ZZ(%s)' % num, 'crate::zz(%s)' % num)))
lib = tree / 'src/lib.rs'; s = lib.read_text()
if 'fn zz(' not in s:
    lib.write_text(s + '''
/// A planted fault's switch.
#[doc(hidden)]
#[inline(never)]
pub fn zz(n: u32) -> bool {
    static N: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("ZZ_MUT")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0)
    }) == n
}
''')
print(len(seen) + sum(len(re.findall(r'crate::zz\((\d+)\)', e[3])) for e in F if e[0] is not None), 'planted,', bad, 'bad'); sys.exit(bad > 0)
