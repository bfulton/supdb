//! Tests that read the crate's own source as text, over one lexer
//! (`tests/lex`).
//!
//! The wall: the forms -- the segment format, its readers, the compact form,
//! the engine -- and the encryption modules -- the door's vault, the pager,
//! the envelope, the kernel's key -- do not name each other, beyond the
//! couplings `tests/data/couplings.txt` lists. Each listed line is a scope's
//! count of one token, with the stage expected to take it to zero. The gate
//! holds the totals by (file, token, region): a count that grows anywhere
//! fails, plumbing included, and so does one that falls, until the file is
//! lowered with it, so the file only goes down within a tree; across a
//! change, `sh scripts/check.sh lists` holds it against the base
//! (scripts/ratchet.py), as it holds the door's lists and
//! `tests/data/cost-entries.txt`'s reasons. A coupling moved from one
//! function to another changes no total and passes; the scopes measured and
//! listed are printed beside a failure, to say where.
//!
//! Names are read as the language resolves them, not as a list of the other
//! side's words: on the encryption side every path from `super` or `crate`
//! is resolved against the module it is written in and counted where it
//! leaves the encryption modules and the seam, and so is every such path of
//! the seam's own, which both sides name; an `impl` of a type a file does
//! not define is counted on the encryption side, and one of a seam or
//! encryption type on the form side, its self type resolved through the
//! file's `use .. as` renames and `type` aliases, since a method is named by
//! a neutral word wherever it is called; a macro the encryption side calls
//! and does not define is counted, a std macro's name included where a file
//! under `src/` defines a macro of that name, which shadows the std one; and
//! code from another file (`include`, a `path` attribute, plain or under
//! `cfg_attr`) is counted on both sides.
//!
//! `SUPDB_WALL_PRINT=1` prints the measured table in the file's format. The
//! test never writes the file: a test that wrote it would make raising a
//! count silent. `SUPDB_WALL_ROOT` reads another tree than this crate's, for
//! a red input made by a script.

mod common;
mod lex;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use lex::{count_ci, is_word, regions, words};

/// The encryption side: the door, the cache, the envelope, the kernel's key.
const ENC: &[&str] = &[
    "src/crypt.rs",
    "src/db/dirkey.rs",
    "src/db/pager.rs",
    "src/db/vault.rs",
];

/// The seam both sides may name: `Bytes`, `MmapBytes`, `Paging`, and the
/// table of the files a store keeps in its data file (`db::onefile`), which
/// the door sends a file operation to and the engine makes, opens and
/// lists in its manifest, and which knows of no cipher. Counted
/// against the cipher's tokens with every line staged `stays`, so a new
/// cipher-named predicate there is growth.
const SEAM: &[&str] = &["src/bytes.rs", "src/db/onefile.rs"];

/// The crate's error vocabulary, which both sides name as they name std's
/// `io::Error`: the error every public function answers with, its kinds,
/// its `Result`, and the module that holds them, whose constructors the
/// encryption side calls to mark a kind (`error::marked`); and what the
/// tests of both sides share (`litmus`, `scratch`). A path to one of these items
/// counts on neither side. A list of the items, not a pattern: any other
/// path from either side is judged as it was.
const NEUTRAL: &[&str] = &[
    "crate::Error",
    "crate::ErrorKind",
    "crate::Result",
    "crate::error",
    "crate::litmus",
    "crate::scratch",
];

/// The files of those items, held the other way: they name nothing of
/// either side, so that neither reaches the other through them.
const NEUTRAL_FILES: &[&str] = &["src/error.rs", "src/litmus.rs", "src/scratch.rs"];

/// `NEUTRAL` as module paths, for the walk of a path (`paths_out`).
fn neutral_paths() -> Vec<Vec<String>> {
    NEUTRAL
        .iter()
        .map(|p| {
            p.strip_prefix("crate::")
                .expect("a crate path")
                .split("::")
                .map(String::from)
                .collect()
        })
        .collect()
}

/// The paths out of a file neither side owns: every path from
/// `crate` or `super` that leaves it, each a hit at its first word.
fn neutral_paths_out(file: &str, s: &[char]) -> Vec<usize> {
    let mut hits = Vec::new();
    let mut seen = BTreeSet::new();
    let own = vec![module_of(file)];
    for (at, w) in words(s) {
        if w != "super" && w != "crate" || seen.contains(&at) {
            continue;
        }
        let b = back_ws(s, at);
        if b >= 2 && s[b - 1] == ':' && s[b - 2] == ':' {
            continue;
        }
        let p = if w == "crate" {
            Vec::new()
        } else {
            let m = module_of(file);
            m[..m.len().saturating_sub(1)].to_vec()
        };
        let k = skip_ws(s, at + w.len());
        if starts(s, k, "::") {
            walk_path(s, k, p, at, &own, &mut hits, &mut seen);
        } else if word_at(s, k).as_deref() == Some("as") {
            hits.push(at);
        }
    }
    hits.sort();
    hits.dedup();
    hits
}

/// The crate root: the modules and the re-exports of both sides. Counted
/// against the cipher's tokens with every line staged `stays`, since a
/// re-export is an alias: an encryption item re-exported under a neutral
/// name is named by that name in the forms, which the gate counts there
/// (`crate-root alias of an encryption item`).
const ROOT: &[&str] = &["src/lib.rs"];

/// The modules of the encryption side, as a path names them.
const ENC_MODS: &[&str] = &["vault", "pager", "crypt", "dirkey"];

/// The form side: everything that reads or writes a form.
const FORM: &[&str] = &[
    "src/blob.rs",
    "src/block.rs",
    "src/db.rs",
    "src/db/blocks.rs",
    "src/db/guided.rs",
    "src/db/loom_models.rs",
    "src/db/zfile.rs",
    "src/db/zlz4.rs",
    "src/db/zpages.rs",
    "src/db/zselect.rs",
    "src/flatindex.rs",
    "src/format.rs",
    "src/index.rs",
    "src/not_lent.rs",
    "src/ordindex.rs",
    "src/reserve.rs",
    "src/sync.rs",
    "src/wasmapi.rs",
];

/// The vault's functions that are the door every file operation of the
/// engine goes through, a plain store's included, and so name no cipher:
/// the words a failure's error is made with, the plain I/O verbs, the asks
/// whether the device has room for more beside a store (`room_for`, and its
/// answer `Given`) and whether its filesystem has links (`takes_links`), the
/// directory's guards and fsync counters, a party's held handle on a directory or a
/// file for its syncs (`HeldDir`, `Watch`) and a test's mark of a failed
/// sync on one, the table of a store kept in one file by
/// its directory -- a plain store's (`one_under`) or whichever store's
/// (`one_of`), whose callers do with it what they do for a plain store --
/// and the I/O trace the tests read, and the mark a failed sync or
/// barrier answers with (`SyncFailed`: `sync_failed`, `is_sync_failure`,
/// `context`, `damaged`, `reworded` and `copied`, which keep it or the
/// raw code under it, and `unmarked`, which takes it
/// off a failure of files the store does not keep), which says of a sync's answer what a
/// party that hears it keeps, and what a call refused for good is told by
/// and answered with (`Linked`, `takes_no_link`, `not_here`, `wanted`,
/// `mapped`, `SYNCS`). Any other
/// `vault::name` a form writes is counted under its own name. `vault::real`
/// is not one: it is the log's name passed through to the directory under a
/// cipher. `File` is the type every one of those opens and creates answers,
/// a plain store's file under it: what the engine does with a file it does
/// through that type's methods, so a form names it wherever it holds one.
const DOOR: &[&str] = &[
    "File",
    "create",
    "create_rw",
    "open",
    "open_write",
    "open_append",
    "open_slot",
    "map",
    "map_copied",
    "lends_copied",
    "rename",
    "put_aside",
    "hard_link",
    "Linked",
    "takes_no_link",
    "takes_links",
    "remove_file",
    "remove_temps",
    "remove_emptied",
    "remove_dir",
    "room_for",
    "Given",
    "names",
    "len",
    "exists",
    "is_file",
    "is_dir",
    "read",
    "sync_dir",
    "sync_dir_alone",
    "mark_dir_lost",
    "copy",
    "dir_exists",
    "open_rw",
    "open_lock",
    "is_at",
    "sync_file",
    "sync_slot",
    "sync_made",
    "drop_pages",
    "drop_pages_but",
    "copy_held",
    "try_exists",
    "hold_one",
    "one_under",
    "one_of",
    "kill_one",
    "OneHeld",
    "clear_file",
    "map_clear",
    "ride",
    "guard",
    "guarded",
    "renew_entry",
    "made_anew",
    "unguard",
    "adopt_guard",
    "forget_guards",
    "GUARD_SUFFIX",
    "guard_path",
    "DIR_LOST_MARK",
    "note",
    "note_file",
    "trace_io",
    "traced_descriptors",
    "HeldDir",
    "hold_dir",
    "lock_dir",
    "Watch",
    "watch",
    "mark_failed",
    "mark_failed_dir",
    "sync_failed",
    "is_sync_failure",
    "context",
    "said",
    "damaged",
    "reworded",
    "copied",
    "unmarked",
    "not_here",
    "wanted",
    "mapped",
    "SYNCS",
];

/// The stages a line may name.
const STAGES: &[&str] = &[
    "G1",
    "G3",
    "R4",
    "S1",
    "S4 (conditional; else stays)",
    "S5",
    "S6",
    "stays",
];

fn word_in(s: &[char], set: &[&str]) -> usize {
    words(s)
        .iter()
        .filter(|(_, w)| set.contains(&w.as_str()))
        .count()
}

fn starts(s: &[char], i: usize, lit: &str) -> bool {
    lit.chars()
        .enumerate()
        .all(|(k, c)| s.get(i + k) == Some(&c))
}

fn boundary_before(s: &[char], i: usize) -> bool {
    i == 0 || !is_word(s[i - 1])
}

fn boundary_at(s: &[char], i: usize) -> bool {
    i >= s.len() || !is_word(s[i])
}

/// An alternative of a pattern: the length it matches at an index, if any.
type Alt<'a> = &'a dyn Fn(&[char], usize) -> Option<usize>;

/// A side's token classes over one line of code, given the crate root's
/// aliases of encryption items: (class, occurrences).
type Tokens = fn(&str, &[String]) -> Vec<(String, usize)>;

/// Leftmost, non-overlapping matches of alternatives at each position,
/// first alternative first: each answers the length it matched at `i`.
fn leftmost(s: &[char], alts: &[Alt]) -> usize {
    let (mut i, mut n) = (0, 0);
    'pos: while i < s.len() {
        for a in alts {
            if let Some(len) = a(s, i) {
                n += 1;
                i += len.max(1);
                continue 'pos;
            }
        }
        i += 1;
    }
    n
}

/// A literal at `i`, with a word boundary before it if `before` and after
/// it if `after`.
fn lit(s: &[char], i: usize, l: &str, before: bool, after: bool) -> Option<usize> {
    let len = l.chars().count();
    (starts(s, i, l) && (!before || boundary_before(s, i)) && (!after || boundary_at(s, i + len)))
        .then_some(len)
}

/// The cipher's vocabulary with no crate-root aliases, for the unit tests.
fn cipher_tokens(code: &str) -> Vec<(String, usize)> {
    cipher_tokens_in(code, &[])
}

/// `k` moved past any whitespace.
fn skip_ws(s: &[char], mut k: usize) -> usize {
    while k < s.len() && s[k].is_whitespace() {
        k += 1;
    }
    k
}

/// The index just past the last non-whitespace character before `k`.
fn back_ws(s: &[char], mut k: usize) -> usize {
    while k > 0 && s[k - 1].is_whitespace() {
        k -= 1;
    }
    k
}

/// The word that starts at `k`, if one does.
fn word_at(s: &[char], k: usize) -> Option<String> {
    if k >= s.len() || !is_word(s[k]) || !boundary_before(s, k) {
        return None;
    }
    let mut e = k;
    while e < s.len() && is_word(s[e]) {
        e += 1;
    }
    Some(s[k..e].iter().collect())
}

/// The word that ends at `k`, if one does.
fn word_before(s: &[char], k: usize) -> Option<String> {
    if k == 0 || !is_word(s[k - 1]) {
        return None;
    }
    let mut b = k;
    while b > 0 && is_word(s[b - 1]) {
        b -= 1;
    }
    Some(s[b..k].iter().collect())
}

/// The index of the bracket that closes the one at `open`.
fn close_of(s: &[char], open: usize) -> usize {
    let (o, c) = match s[open] {
        '{' => ('{', '}'),
        '(' => ('(', ')'),
        '[' => ('[', ']'),
        _ => unreachable!("not an opening bracket"),
    };
    let mut d = 0;
    for (k, &ch) in s.iter().enumerate().skip(open) {
        if ch == o {
            d += 1;
        } else if ch == c {
            d -= 1;
            if d == 0 {
                return k;
            }
        }
    }
    s.len()
}

/// A file's lines as one text, flat (literals blanked) or as code, with
/// the line each character is on.
fn joined(lines: &[lex::Line], flat: bool) -> (Vec<char>, Vec<usize>) {
    let mut text: Vec<char> = Vec::new();
    let mut line_of: Vec<usize> = Vec::new();
    for (ln, l) in lines.iter().enumerate() {
        let t = if flat { &l.flat } else { &l.code };
        for c in t.chars().chain(std::iter::once('\n')) {
            text.push(c);
            line_of.push(ln);
        }
    }
    (text, line_of)
}

/// Code a file takes from another file than itself, by where each is
/// written in a file's flat text: the word `include` (the macro, called or
/// renamed), and a module's `path` attribute, plain or as an argument of a
/// `cfg_attr`, so code the lists do not name is no way round them.
fn outside_at(s: &[char]) -> Vec<usize> {
    let mut out: Vec<usize> = words(s)
        .into_iter()
        .filter(|(_, w)| w == "include")
        .map(|(at, _)| at)
        .collect();
    for i in 0..s.len() {
        if s[i] != '#' {
            continue;
        }
        let mut k = skip_ws(s, i + 1);
        if s.get(k) == Some(&'!') {
            k = skip_ws(s, k + 1);
        }
        if s.get(k) != Some(&'[') {
            continue;
        }
        let end = close_of(s, k);
        let k = skip_ws(s, k + 1);
        match word_at(s, k).as_deref() {
            Some("path") => out.push(i),
            Some("cfg_attr") => {
                for (at, w) in words(&s[k..end]) {
                    let e = skip_ws(s, k + at + 4);
                    if w == "path" && s.get(e) == Some(&'=') {
                        out.push(k + at);
                    }
                }
            }
            _ => {}
        }
    }
    out.sort();
    out
}

/// How many places code is taken from outside the file, for the unit tests.
fn outside(s: &[char]) -> usize {
    outside_at(s).len()
}

/// Every `vault::NAME` whose NAME is not a door verb, by the place of its
/// `vault`, whitespace and line breaks allowed around the `::`.
fn vault_named(s: &[char]) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for (at, w) in words(s) {
        if w != "vault" {
            continue;
        }
        let j = skip_ws(s, at + 5);
        if !starts(s, j, "::") {
            continue;
        }
        if let Some(name) = word_at(s, skip_ws(s, j + 2)) {
            if !DOOR.contains(&name.as_str()) {
                out.push((at, format!("vault::{name}")));
            }
        }
    }
    out
}

/// A file's module path from its place under `src/`.
fn module_of(file: &str) -> Vec<String> {
    let rel = file
        .strip_prefix("src/")
        .and_then(|f| f.strip_suffix(".rs"))
        .unwrap_or(file);
    let mut p: Vec<String> = rel.split('/').map(String::from).collect();
    if matches!(p.last().map(String::as_str), Some("lib" | "mod")) {
        p.pop();
    }
    p
}

/// The inline modules of a flat text: (open brace, close brace, name).
fn inline_mods(s: &[char]) -> Vec<(usize, usize, String)> {
    let mut out = Vec::new();
    for (at, w) in words(s) {
        if w != "mod" {
            continue;
        }
        let k = skip_ws(s, at + 3);
        let Some(name) = word_at(s, k) else { continue };
        let o = skip_ws(s, k + name.chars().count());
        if s.get(o) == Some(&'{') {
            out.push((o, close_of(s, o), name));
        }
    }
    out
}

/// Every place a path of an encryption file leaves the encryption modules
/// and the seam: a path from `super` or `crate` (`$crate` too), resolved
/// against the module it is written in, that names something outside them
/// -- a module, an item, a glob, an element of a group -- or ends above
/// them; `use crate as x` and `extern crate`.
fn paths_out(file: &str, s: &[char]) -> Vec<usize> {
    let allowed: Vec<Vec<String>> = ENC
        .iter()
        .chain(SEAM)
        .map(|f| module_of(f))
        .chain(neutral_paths())
        .collect();
    let mods = inline_mods(s);
    let here = |p: usize| {
        let mut m = module_of(file);
        for (o, c, name) in &mods {
            if *o < p && p < *c {
                m.push(name.clone());
            }
        }
        m
    };
    let mut hits = Vec::new();
    // A group's elements are resolved by the group's walk, from the path
    // before the group, and never again from the module.
    let mut seen = BTreeSet::new();
    for (at, w) in words(s) {
        if w != "super" && w != "crate" || seen.contains(&at) {
            continue;
        }
        let b = back_ws(s, at);
        if b >= 2 && s[b - 1] == ':' && s[b - 2] == ':' {
            // Inside a longer path, but for `self::super`.
            if !(w == "super" && word_before(s, back_ws(s, b - 2)).as_deref() == Some("self")) {
                continue;
            }
        }
        if w == "crate" && word_before(s, b).as_deref() == Some("extern") {
            hits.push(at);
            continue;
        }
        let p = if w == "crate" {
            Vec::new()
        } else {
            let mut h = here(at);
            h.pop();
            h
        };
        let k = skip_ws(s, at + w.len());
        if starts(s, k, "::") {
            walk_path(s, k, p, at, &allowed, &mut hits, &mut seen);
        } else if word_at(s, k).as_deref() == Some("as") && !within(&p, &allowed) {
            hits.push(at);
        }
    }
    hits.sort();
    hits.dedup();
    hits
}

fn within(p: &[String], allowed: &[Vec<String>]) -> bool {
    allowed.iter().any(|a| p.starts_with(a))
}

fn above(p: &[String], allowed: &[Vec<String>]) -> bool {
    allowed.iter().any(|a| a.starts_with(p))
}

/// Follows a path from `k` (at a `::` or past a segment) with `p` the
/// module reached so far; a path that leaves `allowed` is a hit at `at`.
fn walk_path(
    s: &[char],
    mut k: usize,
    mut p: Vec<String>,
    at: usize,
    allowed: &[Vec<String>],
    hits: &mut Vec<usize>,
    seen: &mut BTreeSet<usize>,
) {
    loop {
        // A `super` after any segment climbs before anything is judged.
        let j = skip_ws(s, k);
        if starts(s, j, "::") {
            let w = skip_ws(s, j + 2);
            if word_at(s, w).as_deref() == Some("super") {
                p.pop();
                k = w + 5;
                continue;
            }
        }
        if within(&p, allowed) {
            return;
        }
        if !above(&p, allowed) {
            hits.push(at);
            return;
        }
        let j = skip_ws(s, k);
        if !starts(s, j, "::") {
            // The path ends at the crate or at a module above the allowed ones.
            hits.push(at);
            return;
        }
        let j = skip_ws(s, j + 2);
        if s.get(j) == Some(&'{') {
            path_group(s, j, &p, allowed, hits, seen);
            return;
        }
        let Some(w) = word_at(s, j) else {
            // A glob, or something no path continues with.
            hits.push(at);
            return;
        };
        if w != "self" {
            p.push(w.clone());
        }
        k = j + w.chars().count();
    }
}

/// The elements of a `{..}` group at `open`, each a path from `p`.
fn path_group(
    s: &[char],
    open: usize,
    p: &[String],
    allowed: &[Vec<String>],
    hits: &mut Vec<usize>,
    seen: &mut BTreeSet<usize>,
) {
    let close = close_of(s, open);
    let mut e = open + 1;
    while e < close {
        let k = skip_ws(s, e);
        if k >= close {
            break;
        }
        match s[k] {
            '{' => path_group(s, k, p, allowed, hits, seen),
            '*' if !within(p, allowed) => hits.push(k),
            _ => {
                if let Some(w) = word_at(s, k) {
                    seen.insert(k);
                    let mut q = p.to_vec();
                    match w.as_str() {
                        "self" => {
                            if !within(&q, allowed) {
                                hits.push(k);
                            }
                        }
                        "super" => {
                            q.pop();
                            walk_path(s, k + 5, q, k, allowed, hits, seen);
                        }
                        _ => {
                            q.push(w.clone());
                            walk_path(s, k + w.chars().count(), q, k, allowed, hits, seen);
                        }
                    }
                }
            }
        }
        // On to the element after the next comma at this group's depth.
        let mut d = 0;
        let mut m = k;
        while m < close {
            match s[m] {
                '{' | '(' | '[' => d += 1,
                '}' | ')' | ']' => d -= 1,
                ',' if d == 0 => break,
                _ => {}
            }
            m += 1;
        }
        e = m + 1;
    }
}

/// The names a file defines as types: after `struct`, `enum`, `union`,
/// `trait` and `type`.
fn types_defined(s: &[char]) -> BTreeSet<String> {
    let ws = words(s);
    let mut out = BTreeSet::new();
    for (at, w) in &ws {
        if ["struct", "enum", "union", "trait", "type"].contains(&w.as_str()) {
            if let Some(name) = word_at(s, skip_ws(s, at + w.len())) {
                out.insert(name);
            }
        }
    }
    out
}

/// The leaves of every `use` tree of a flat text: each path's segments
/// from its root, groups expanded, and the name a leaf is renamed to.
fn use_leaves(s: &[char]) -> Vec<(Vec<String>, Option<String>)> {
    fn tree(
        s: &[char],
        mut k: usize,
        end: usize,
        mut segs: Vec<String>,
        out: &mut Vec<(Vec<String>, Option<String>)>,
    ) -> usize {
        loop {
            k = skip_ws(s, k);
            if starts(s, k, "::") {
                k += 2;
                continue;
            }
            if k >= end {
                out.push((segs, None));
                return k;
            }
            match s[k] {
                '{' => {
                    let close = close_of(s, k).min(end);
                    let mut e = k + 1;
                    while e < close {
                        e = skip_ws(s, tree(s, e, close, segs.clone(), out));
                        if s.get(e) == Some(&',') {
                            e += 1;
                        } else {
                            break;
                        }
                    }
                    return close + 1;
                }
                '*' => {
                    segs.push("*".into());
                    out.push((segs, None));
                    return k + 1;
                }
                '$' => k += 1,
                _ => {
                    let Some(w) = word_at(s, k) else {
                        out.push((segs, None));
                        return k;
                    };
                    k += w.chars().count();
                    if w == "as" {
                        let a = skip_ws(s, k);
                        let alias = word_at(s, a);
                        let past = a + alias.as_ref().map_or(0, |x| x.chars().count());
                        out.push((segs, alias));
                        return past;
                    }
                    segs.push(w);
                }
            }
        }
    }
    let mut out = Vec::new();
    for (at, w) in words(s) {
        if w != "use" {
            continue;
        }
        let end = (at + 3..s.len()).find(|&k| s[k] == ';').unwrap_or(s.len());
        tree(s, at + 3, end, Vec::new(), &mut out);
    }
    out
}

/// The names a file gives a seam or encryption type: a `use` that renames
/// a path through the seam or an encryption module, or naming such a type,
/// and a `type` alias whose right side names one, to a fixed point.
fn enc_aliases(s: &[char], enc_types: &BTreeSet<String>) -> BTreeSet<String> {
    let through = |segs: &[String]| {
        segs.iter()
            .any(|w| w == "bytes" || ENC_MODS.contains(&w.as_str()))
            || segs.last().is_some_and(|w| enc_types.contains(w))
    };
    let mut out: BTreeSet<String> = use_leaves(s)
        .into_iter()
        .filter_map(|(segs, alias)| {
            let segs: Vec<String> = segs.into_iter().filter(|w| w != "self").collect();
            alias.filter(|_| through(&segs))
        })
        .collect();
    let ws = words(s);
    let mut rhs: Vec<(String, Vec<(usize, String)>)> = Vec::new();
    for (at, w) in &ws {
        if w != "type" {
            continue;
        }
        let Some(name) = word_at(s, skip_ws(s, at + 4)) else {
            continue;
        };
        let end = (at + 4..s.len()).find(|&k| s[k] == ';').unwrap_or(s.len());
        let Some(eq) = (at + 4..end).find(|&k| s[k] == '=') else {
            continue;
        };
        rhs.push((
            name,
            words(&s[eq..end])
                .into_iter()
                .map(|(o, w)| (eq + o, w))
                .collect(),
        ));
    }
    loop {
        let before = out.len();
        for (name, ws) in &rhs {
            let names = ws.iter().any(|(o, w)| {
                enc_types.contains(w)
                    || out.contains(w)
                    || ((w == "bytes" || ENC_MODS.contains(&w.as_str()))
                        && starts(s, skip_ws(s, o + w.chars().count()), "::"))
            });
            if names {
                out.insert(name.clone());
            }
        }
        if out.len() == before {
            return out;
        }
    }
}

/// Every `impl` item of a flat text: (its place, the name of its self
/// type, the names its generics declare).
fn impls(s: &[char]) -> Vec<(usize, String, BTreeSet<String>)> {
    let mut out = Vec::new();
    for (at, w) in words(s) {
        if w != "impl" {
            continue;
        }
        let b = back_ws(s, at);
        let item = b == 0
            || "};{]".contains(s[b - 1])
            || matches!(word_before(s, b).as_deref(), Some("unsafe" | "default"));
        if !item {
            continue;
        }
        let mut k = skip_ws(s, at + 4);
        let mut generics = BTreeSet::new();
        if s.get(k) == Some(&'<') {
            let mut d = 0;
            let mut e = k;
            while e < s.len() {
                match s[e] {
                    '<' => d += 1,
                    '>' if s[e - 1] != '-' => {
                        d -= 1;
                        if d == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                e += 1;
            }
            generics.extend(words(&s[k..e]).into_iter().map(|(_, w)| w));
            k = e + 1;
        }
        // The header's words at depth zero, to its body or its `where`.
        let mut d = 0i32;
        let mut top: Vec<String> = Vec::new();
        let mut e = k;
        while e < s.len() {
            let ch = s[e];
            if d == 0 && ch == '{' {
                break;
            }
            match ch {
                '<' | '(' | '[' => d += 1,
                '>' if s[e - 1] != '-' => d -= 1,
                ')' | ']' => d -= 1,
                _ => {}
            }
            if let Some(w) = word_at(s, e) {
                let n = w.chars().count();
                if d == 0 {
                    if w == "where" {
                        break;
                    }
                    if !(e > 0 && s[e - 1] == '\'') {
                        top.push(w);
                    }
                }
                e += n;
                continue;
            }
            e += 1;
        }
        // The self type is the header's last path, after any `for`; one
        // written from `std`, `core` or `alloc` is the standard library's,
        // whatever its last word, which a type of the crate's may share
        // (`impl From<ZError> for std::io::Error` beside `crate::Error`).
        let self_path = match top.iter().rposition(|w| w == "for") {
            Some(i) => &top[i + 1..],
            None => &top[..],
        };
        if self_path
            .first()
            .is_some_and(|w| matches!(w.as_str(), "std" | "core" | "alloc"))
        {
            continue;
        }
        let name = top
            .iter()
            .rev()
            .find(|w| !["mut", "dyn", "const", "crate", "super", "self"].contains(&w.as_str()));
        if let Some(name) = name {
            out.push((at, name.clone(), generics));
        }
    }
    out
}

/// The macros the standard library gives every file.
const STD_MACROS: &[&str] = &[
    "assert",
    "assert_eq",
    "assert_ne",
    "cfg",
    "column",
    "compile_error",
    "concat",
    "dbg",
    "debug_assert",
    "debug_assert_eq",
    "debug_assert_ne",
    "env",
    "eprint",
    "eprintln",
    "file",
    "format",
    "format_args",
    "include_bytes",
    "include_str",
    "line",
    "matches",
    "module_path",
    "option_env",
    "panic",
    "print",
    "println",
    "stringify",
    "thread_local",
    "todo",
    "unimplemented",
    "unreachable",
    "vec",
    "write",
    "writeln",
];

/// The keywords a `!` can follow in an expression (`if !x`, `return !x`).
const KEYWORDS: &[&str] = &[
    "as", "await", "box", "break", "const", "continue", "else", "for", "if", "in", "let", "loop",
    "match", "move", "mut", "ref", "return", "static", "unsafe", "where", "while", "yield",
];

/// The names a flat text's `macro_rules` define.
fn macros_defined(s: &[char]) -> BTreeSet<String> {
    words(s)
        .iter()
        .filter(|(at, w)| w == "macro_rules" && s.get(skip_ws(s, at + 11)) == Some(&'!'))
        .filter_map(|(at, _)| word_at(s, skip_ws(s, skip_ws(s, at + 11) + 1)))
        .collect()
}

/// Every macro call of a flat text to a macro neither the standard library
/// nor the file defines: a macro defined in a parent module before the
/// file's `mod` is in scope there by its bare name, and carries its body,
/// and under a std macro's name it shadows the std one, so a std name is
/// exempt only where no file under `src/` (`shadowed`) defines it.
fn macros_outside(s: &[char], shadowed: &BTreeSet<String>) -> Vec<usize> {
    let ws = words(s);
    let own = macros_defined(s);
    ws.iter()
        .filter(|(at, w)| {
            let k = skip_ws(s, at + w.chars().count());
            s.get(k) == Some(&'!')
                && matches!(s.get(skip_ws(s, k + 1)), Some('(' | '[' | '{'))
                && w != "include"
                && !KEYWORDS.contains(&w.as_str())
                && !(STD_MACROS.contains(&w.as_str()) && !shadowed.contains(w))
                && !own.contains(w)
        })
        .map(|(at, _)| *at)
        .collect()
}

/// The cipher's vocabulary, counted in the form files, the seam and the
/// crate root.
fn cipher_tokens_in(code: &str, aliases: &[String]) -> Vec<(String, usize)> {
    let s: Vec<char> = code.chars().collect();
    let ws = words(&s);
    let mut out: Vec<(String, usize)> = Vec::new();
    let mut add = |name: &str, n: usize| {
        if n > 0 {
            out.push((name.to_string(), n));
        }
    };
    // The build's feature named in a `cfg` is the build's word, not the
    // cipher's: a form compiled out of a build without it names nothing of
    // the encryption by saying so.
    let code = &code.replace("feature = \"cipher\"", "");
    add("cipher", count_ci(code, "cipher"));
    add("crypt", count_ci(code, "crypt"));
    add("envelope", count_ci(code, "envelope"));
    add(
        "pager",
        ws.iter()
            .filter(|(_, w)| w.starts_with("pager") || w.starts_with("Pager"))
            .count(),
    );
    add(
        "paged",
        ws.iter()
            .filter(|(at, w)| {
                w == "Paged"
                    || w == "Paging"
                    || (w.starts_with("paged_") && w.len() > 6)
                    || (w == "paged" && *at >= 2 && s[at - 2] == ':' && s[at - 1] == ':')
            })
            .count(),
    );
    add(
        "attn/rest word",
        word_in(&s, &["ATTN_PAGED", "REST_HERE", "AHEAD_REST"]),
    );
    add(
        "unlent/unlend",
        word_in(&s, &["unlent", "unlend", "Unlent"]),
    );
    add("MergeRest/NoRest", word_in(&s, &["MergeRest", "NoRest"]));
    add(
        "piecewise/ASK_PIECES",
        word_in(&s, &["piecewise", "ASK_PIECES"]),
    );
    add(
        "run logged",
        word_in(&s, &["RUN_LOGGED", "log_run", "log_run_again", "logged"]),
    );
    add(
        "sealed log/manifest",
        word_in(
            &s,
            &[
                "WAL_SEALED_LEN",
                "log_begin",
                "log_resume",
                "seal_into",
                "open_records",
                "seal_manifest",
                "open_manifest",
                "adopt_all",
                "FileKey",
            ],
        ),
    );
    add(
        "vault/pager method",
        leftmost(
            &s,
            &[
                &|s, i| lit(s, i, ".pager()", false, false),
                &|s, i| lit(s, i, ".set_grace(", false, false),
                &|s, i| lit(s, i, ".crowded(", false, false),
                &|s, i| lit(s, i, ".swamped(", false, false),
                &|s, i| {
                    if !starts(s, i, ".breathe") {
                        return None;
                    }
                    let mut k = i + 8;
                    while k < s.len() && is_word(s[k]) {
                        k += 1;
                    }
                    (s.get(k) == Some(&'(')).then_some(k + 1 - i)
                },
                &|s, i| lit(s, i, "v.persist(", true, false),
            ],
        ) + ws
            .iter()
            .filter(|(at, w)| {
                // `vault` called as a method or by its path: `.vault(..)`,
                // `Held::vault(h)`, spaces allowed where Rust allows them.
                if w != "vault" {
                    return false;
                }
                let mut b = *at;
                while b > 0 && s[b - 1].is_whitespace() {
                    b -= 1;
                }
                let called =
                    b >= 1 && s[b - 1] == '.' || b >= 2 && s[b - 2] == ':' && s[b - 1] == ':';
                let mut k = at + 5;
                while k < s.len() && s[k].is_whitespace() {
                    k += 1;
                }
                called && s.get(k) == Some(&'(')
            })
            .count(),
    );
    add(
        "held build",
        ws.iter()
            .filter(|(at, w)| {
                w == "Walked"
                    && !(*at >= 2 && s[at - 2] == ':' && s[at - 1] == ':')
                    && s.get(at + 6) != Some(&'(')
            })
            .count()
            + leftmost(&s, &[&|s, i| lit(s, i, "SegSrc::Kept", false, false)]),
    );
    add("dirkey", word_in(&s, &["dirkey", "DirKey"]));
    add(
        "crate-root alias of an encryption item",
        ws.iter().filter(|(_, w)| aliases.contains(w)).count(),
    );
    // `use` .. a module of the encryption side, before the statement's `;`.
    let mut uses = 0;
    let mut from = 0;
    for (at, w) in &ws {
        if w != "use" || *at < from {
            continue;
        }
        let end = (at + 3..s.len()).find(|&k| s[k] == ';').unwrap_or(s.len());
        let last = ws.iter().rfind(|(b, x)| {
            *b >= at + 3
                && b + x.len() <= end
                && ["vault", "pager", "crypt", "dirkey"].contains(&x.as_str())
        });
        if let Some((b, x)) = last {
            uses += 1;
            from = b + x.len();
        }
    }
    add("use of an encryption module", uses);
    add(
        "vault (field or module word)",
        ws.iter()
            .filter(|(at, w)| {
                if w != "vault" {
                    return false;
                }
                let k = skip_ws(&s, at + 5);
                !starts(&s, k, "::") && s.get(k) != Some(&'(')
            })
            .count(),
    );
    out
}

/// The forms' vocabulary, counted in the encryption files.
fn form_tokens(code: &str) -> Vec<(String, usize)> {
    let s: Vec<char> = code.chars().collect();
    let ws = words(&s);
    let mut out = Vec::new();
    let mut add = |name: &str, n: usize| {
        if n > 0 {
            out.push((name.to_string(), n));
        }
    };
    add(
        "file name prefix/suffix",
        leftmost(
            &s,
            &[
                &|s, i| lit(s, i, "seg-", false, false),
                &|s, i| lit(s, i, "pcs-", false, false),
                &|s, i| lit(s, i, "par-", true, false),
                &|s, i| lit(s, i, "ord-", true, false),
                &|s, i| lit(s, i, "zpg", false, false),
                &|s, i| lit(s, i, "wal-", true, false),
                &|s, i| lit(s, i, "spare-", true, false),
                &|s, i| lit(s, i, "direct-", true, false),
                &|s, i| lit(s, i, "compact-", true, false),
                &|s, i| lit(s, i, "tier-", true, false),
                &|s, i| lit(s, i, "seal-", true, false),
                &|s, i| lit(s, i, ".sup", false, true),
                &|s, i| lit(s, i, ".oidx", false, true),
            ],
        ),
    );
    add("manifest", count_ci(code, "manifest"));
    add(
        "kind of form file",
        leftmost(
            &s,
            &[
                &|s, i| lit(s, i, "Kind::Seg", false, true),
                &|s, i| lit(s, i, "Kind::Ord", false, true),
                &|s, i| lit(s, i, "Kind::Form", false, true),
                &|s, i| lit(s, i, "\".o\"", false, false),
                &|s, i| lit(s, i, "\".z\"", false, false),
            ],
        ),
    );
    add(
        "seg/ord/form ident",
        word_in(&s, &["seg", "segs", "ord", "form"]),
    );
    add(
        "form type",
        word_in(
            &s,
            &[
                "Blob",
                "SegmentWriter",
                "ZFile",
                "OrdIndex",
                "Wal",
                "MemTable",
                "Manifest",
                "FlatIndex",
            ],
        ) + leftmost(&s, &[&|s, i| lit(s, i, "Db::", true, false)]),
    );
    add(
        "form module path",
        ws.iter()
            .filter(|(at, w)| {
                [
                    "zfile",
                    "zpages",
                    "zselect",
                    "ordindex",
                    "flatindex",
                    "blob",
                    "block",
                    "index",
                    "format",
                    "reserve",
                ]
                .contains(&w.as_str())
                    && starts(&s, at + w.chars().count(), "::")
            })
            .count(),
    );
    const LOG: &[&str] = &[
        "LogCipher",
        "log_begin",
        "log_resume",
        "seal_into",
        "open_records",
        "RECORD_HEAD",
    ];
    add(
        "log record",
        leftmost(
            &s,
            &[
                &|s, i| {
                    if !boundary_before(s, i) || !is_word(s[i]) {
                        return None;
                    }
                    let mut k = i;
                    while k < s.len() && is_word(s[k]) {
                        k += 1;
                    }
                    let w: String = s[i..k].iter().collect();
                    LOG.contains(&w.as_str()).then_some(k - i)
                },
                // A quoted run, as the characters fall, holding the word `log`.
                &|s, i| {
                    let q = if s[i] == 'b' && s.get(i + 1) == Some(&'"') {
                        i + 1
                    } else if s[i] == '"' {
                        i
                    } else {
                        return None;
                    };
                    let r = (q + 1..s.len()).find(|&k| s[k] == '"')?;
                    let inner = &s[q + 1..r];
                    let has = (0..inner.len()).any(|k| {
                        starts(inner, k, "log")
                            && boundary_before(s, q + 1 + k)
                            && boundary_at(s, q + 1 + k + 3)
                    });
                    has.then_some(r + 1 - i)
                },
            ],
        ),
    );
    add(
        "passes(",
        ws.iter()
            .filter(|(at, w)| w == "passes" && s.get(at + 6) == Some(&'('))
            .count(),
    );
    // A macro carries what its body names to wherever it is called, and its
    // call names none of it.
    add("macro", word_in(&s, &["macro_export", "macro_rules"]));
    out
}

/// The items `use` statements take from an encryption module, by the line
/// each is named on: every name after the module's word, the name it is
/// given where it is renamed, `self` as the module; a statement that ends
/// at the module is the module.
fn enc_use_items(lines: &[lex::Line]) -> Vec<(usize, String)> {
    let (text, line_of) = joined(lines, false);
    let ws = words(&text);
    let mut out = Vec::new();
    let mut i = 0;
    while i < ws.len() {
        if ws[i].1 != "use" {
            i += 1;
            continue;
        }
        let end = (ws[i].0..text.len())
            .find(|&k| text[k] == ';')
            .unwrap_or(text.len());
        let stmt: Vec<&(usize, String)> =
            ws[i + 1..].iter().take_while(|(at, _)| *at < end).collect();
        i += 1 + stmt.len();
        let Some(m) = stmt
            .iter()
            .position(|(_, w)| ENC_MODS.contains(&w.as_str()))
        else {
            continue;
        };
        let after = &stmt[m + 1..];
        if after.is_empty() {
            out.push((line_of[stmt[m].0], stmt[m].1.clone()));
        }
        for (j, (at, w)) in after.iter().enumerate() {
            if w == "as" || after.get(j + 1).is_some_and(|(_, x)| x == "as") {
                continue;
            }
            let name = if w == "self" {
                stmt[m].1.clone()
            } else {
                w.clone()
            };
            out.push((line_of[*at], name));
        }
    }
    out
}

/// The names the crate root gives encryption items that no other cipher
/// token already catches wherever they are written.
fn root_aliases(src: &BTreeMap<String, String>) -> Vec<String> {
    let lines = regions(&src[ROOT[0]]);
    let mut out: Vec<String> = enc_use_items(&lines)
        .into_iter()
        .map(|(_, w)| w)
        .filter(|w| cipher_tokens(w).is_empty())
        .collect();
    out.sort();
    out.dedup();
    out
}

type Key = (String, String, String, String); // file, scope, token, region

/// One counted occurrence, for the message.
struct Hit {
    file: String,
    line: usize,
    scope: String,
    token: String,
    region: String,
    n: usize,
    code: String,
}

/// The engine's module as one text: `src/db.rs` with its parts and its tests' modules (`#[path]`) in it,
/// each taken out of `src`. A part is a file and not a wall: it sees all of
/// `db` and `db` all of it, by a `pub(super)` on every item, which is what a
/// private item of the one module was, so the text is read without them. A
/// gate over the engine is then of the module, whichever file a line is in.
fn one_engine(src: &mut BTreeMap<String, String>) {
    let mut root = src["src/db.rs"].clone();
    let from = root
        .find("// The engine, by part.")
        .expect("src/db.rs: the parts' declarations");
    let len = root[from..].find("\n\n").expect("the end of them") + 1;
    let decls: String = root.drain(from..from + len).collect();
    let names: Vec<&str> = decls
        .lines()
        .filter(|l| !l.starts_with("//"))
        .map(|l| {
            l.strip_prefix("mod ")
                .and_then(|l| l.strip_suffix(';'))
                .unwrap_or_else(|| panic!("src/db.rs: {l}: among the parts' declarations"))
        })
        .collect();
    // What the engine takes from its parts it has already, in one text.
    for name in &names {
        for vis in ["", "pub ", "pub(crate) "] {
            root = root.replace(&format!("\n{vis}use {name}::*;\n"), "\n");
        }
    }
    assert!(names.len() > 20, "src/db.rs: the parts found: {names:?}");
    let mut parts = String::new();
    for name in &names {
        let text = src
            .remove(&format!("src/db/{name}.rs"))
            .unwrap_or_else(|| panic!("src/db/{name}.rs: a part with no file"));
        let (_, body) = text
            .split_once("\nuse super::*;\n")
            .unwrap_or_else(|| panic!("src/db/{name}.rs: a part begins with `use super::*;`"));
        let body = body
            .replace("pub(super) ", "")
            .replace("pub(in crate::db)", "pub(super)");
        parts.push_str(&body);
    }
    let mut out = String::new();
    let mut lines = root.lines();
    while let Some(l) = lines.next() {
        let Some(file) = l
            .strip_prefix("#[path = \"db/")
            .and_then(|l| l.strip_suffix("\"]"))
        else {
            out.push_str(l);
            out.push('\n');
            continue;
        };
        let name = lines
            .next()
            .and_then(|m| m.strip_prefix("mod ")?.strip_suffix(';'))
            .unwrap_or_else(|| panic!("src/db/{file}: a path with no module under it"));
        let text = src
            .remove(&format!("src/db/{file}"))
            .unwrap_or_else(|| panic!("src/db/{file}: a module with no file"));
        out.push_str(&format!("mod {name} {{\n"));
        for t in text.lines() {
            if !t.is_empty() {
                out.push_str("    ");
                out.push_str(t);
            }
            out.push('\n');
        }
        out.push_str("}\n");
    }
    out.push_str(&parts);
    src.insert("src/db.rs".to_string(), out);
}

/// `one_engine`'s text alone.
fn engine_text() -> String {
    sources(&root()).remove("src/db.rs").expect("src/db.rs")
}

/// The files the wall reads: every file under `src/`, by its path, a file
/// that is not UTF-8 read lossily (only a `.rs` file may be there), the
/// engine's parts read as the one module they are (`one_engine`).
fn sources(root: &Path) -> BTreeMap<String, String> {
    let mut out = source_files(root);
    one_engine(&mut out);
    out
}

/// The files `sources` reads, each part of the engine its own.
fn source_files(root: &Path) -> BTreeMap<String, String> {
    fn walk(dir: &Path, root: &Path, out: &mut BTreeMap<String, String>) {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
            .expect("src/ lists")
            .map(|e| e.expect("an entry").path())
            .collect();
        entries.sort();
        for p in entries {
            if p.is_dir() {
                walk(&p, root, out);
            } else {
                let rel = p
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                let bytes = std::fs::read(&p).expect("a file under src/ reads");
                out.insert(rel, String::from_utf8_lossy(&bytes).into_owned());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(&root.join("src"), root, &mut out);
    out
}

/// Every coupling the sources hold, by (file, scope, token, region), with
/// each hit; or the files no list names, or a listed file that is gone.
fn measure(src: &BTreeMap<String, String>) -> Result<(BTreeMap<Key, usize>, Vec<Hit>), String> {
    let mut errs = Vec::new();
    for f in src.keys().filter(|f| !f.ends_with(".rs")) {
        errs.push(format!(
            "{f} is not a .rs file the wall reads: code under src/ is in a listed .rs file"
        ));
    }
    for f in src.keys().filter(|f| f.ends_with(".rs")) {
        let listed = [ENC, SEAM, ROOT, FORM, NEUTRAL_FILES]
            .iter()
            .any(|l| l.contains(&f.as_str()));
        if !listed {
            errs.push(format!(
                "{f} is on neither side of the wall: name it in tests/source.rs (ENC, FORM, SEAM, ROOT or NEUTRAL_FILES)"
            ));
        }
    }
    for f in NEUTRAL_FILES.iter().filter(|f| src.contains_key(**f)) {
        let lines = regions(&src[*f]);
        let (flat, line_flat) = joined(&lines, true);
        for at in neutral_paths_out(f, &flat) {
            errs.push(format!(
                "{f}:{}: a file on neither side names an item of the crate's outside it",
                line_flat[at] + 1
            ));
        }
    }
    for f in ENC
        .iter()
        .chain(SEAM)
        .chain(ROOT)
        .chain(FORM)
        .chain(NEUTRAL_FILES)
    {
        if !src.contains_key(*f) {
            errs.push(format!(
                "{f} is listed in tests/source.rs and is not in src/"
            ));
        }
    }
    if !errs.is_empty() {
        return Err(errs.join("\n"));
    }
    let mut counts = BTreeMap::new();
    let mut hits = Vec::new();
    let aliases = root_aliases(src);
    // The types the seam and the encryption side define, which a form may
    // not give methods to: a method a form gives a seam type is the form's
    // code that the encryption side calls by a neutral name.
    let enc_types: BTreeSet<String> = ENC
        .iter()
        .chain(SEAM)
        .chain(NEUTRAL_FILES)
        .flat_map(|f| {
            let lines = regions(&src[*f]);
            types_defined(&joined(&lines, true).0)
        })
        .collect();
    // The macros defined under src/, which shadow a std macro of the same
    // name wherever their textual scope reaches (one on the encryption side
    // is counted there as a `macro` already).
    let shadowed: BTreeSet<String> = src
        .iter()
        .filter(|(f, _)| f.ends_with(".rs"))
        .flat_map(|(_, t)| macros_defined(&joined(&regions(t), true).0))
        .collect();
    let sides: [(&[&str], Tokens, bool); 4] = [
        (FORM, cipher_tokens_in, true),
        (SEAM, cipher_tokens_in, true),
        (ROOT, cipher_tokens_in, true),
        (ENC, |c, _| form_tokens(c), false),
    ];
    for (files, tokens, cipher_side) in sides {
        for f in files {
            let lines = regions(&src[*f]);
            let mut per_line: Vec<Vec<(String, usize)>> =
                lines.iter().map(|l| tokens(&l.code, &aliases)).collect();
            let mut bump =
                |ln: usize, tok: &str| match per_line[ln].iter_mut().find(|(t, _)| t == tok) {
                    Some(e) => e.1 += 1,
                    None => per_line[ln].push((tok.to_string(), 1)),
                };
            let (flat, line_flat) = joined(&lines, true);
            for at in outside_at(&flat) {
                bump(line_flat[at], "code from outside the file");
            }
            let own = types_defined(&flat);
            if cipher_side {
                for (ln, _) in enc_use_items(&lines) {
                    bump(ln, "item used from an encryption module");
                }
                // `extern crate self as x` names the crate by a word no path
                // from `super` or `crate` starts with.
                for (at, w) in words(&flat) {
                    if w == "crate"
                        && word_before(&flat, back_ws(&flat, at)).as_deref() == Some("extern")
                    {
                        bump(line_flat[at], "extern crate");
                    }
                }
                let (code, line_code) = joined(&lines, false);
                for (at, tok) in vault_named(&code) {
                    bump(line_code[at], &tok);
                }
                // A self type is resolved through the file's renames and
                // aliases first: `impl M` of `use crate::bytes::MmapBytes as
                // M` or `type M = crate::bytes::MmapBytes` is MmapBytes's.
                let aliased = enc_aliases(&flat, &enc_types);
                for (at, name, generics) in impls(&flat) {
                    let enc = enc_types.contains(&name) && !own.contains(&name)
                        || aliased.contains(&name);
                    if enc && !generics.contains(&name) {
                        bump(line_flat[at], "impl of a seam or encryption type");
                    }
                }
                // The seam is named by both sides, so a path of its own out
                // of the seam and the encryption modules is the vault's way
                // to the forms by one re-export.
                if SEAM.contains(f) {
                    for at in paths_out(f, &flat) {
                        bump(line_flat[at], "path out of the encryption modules");
                    }
                }
            } else {
                for at in paths_out(f, &flat) {
                    bump(line_flat[at], "path out of the encryption modules");
                }
                for (at, name, generics) in impls(&flat) {
                    if !own.contains(&name) && !generics.contains(&name) {
                        bump(line_flat[at], "impl of a type the file does not define");
                    }
                }
                for at in macros_outside(&flat, &shadowed) {
                    bump(line_flat[at], "macro from outside the file");
                }
            }
            for (ln, (l, toks)) in lines.into_iter().zip(per_line).enumerate() {
                let region = if l.test { "test" } else { "code" };
                for (tok, n) in toks {
                    let k = (
                        f.to_string(),
                        l.scope.clone(),
                        tok.clone(),
                        region.to_string(),
                    );
                    *counts.entry(k).or_insert(0) += n;
                    hits.push(Hit {
                        file: f.to_string(),
                        line: ln + 1,
                        scope: l.scope.clone(),
                        token: tok,
                        region: region.into(),
                        n,
                        code: l.code.trim().chars().take(160).collect(),
                    });
                }
            }
        }
    }
    Ok((counts, hits))
}

/// A listed line: its count, stage and reason.
struct Listed {
    count: usize,
    stage: String,
    reason: String,
}

fn parse(text: &str) -> Result<BTreeMap<Key, Listed>, String> {
    let mut out = BTreeMap::new();
    for (i, l) in text.lines().enumerate() {
        if l.starts_with('#') || l.trim().is_empty() {
            continue;
        }
        let c: Vec<&str> = l.split('\t').collect();
        let bad = |why: &str| format!("tests/data/couplings.txt line {}: {why}: {l}", i + 1);
        if c.len() < 6 {
            return Err(bad("fewer than six columns"));
        }
        let count: usize = c[4]
            .parse()
            .map_err(|_| bad("a count that is not a number"))?;
        if !["code", "test"].contains(&c[3]) {
            return Err(bad("a region that is neither code nor test"));
        }
        if !STAGES.contains(&c[5]) {
            return Err(bad("a stage not in tests/source.rs's STAGES"));
        }
        let k = (c[0].into(), c[1].into(), c[2].into(), c[3].into());
        let v = Listed {
            count,
            stage: c[5].into(),
            reason: c.get(6).unwrap_or(&"").to_string(),
        };
        if out.insert(k, v).is_some() {
            return Err(bad("a key listed twice"));
        }
    }
    Ok(out)
}

/// The wall's verdict: the measured totals by (file, token, region) against
/// the listed ones.
fn check(src: &BTreeMap<String, String>, listed: &str) -> Result<(), String> {
    let listed = parse(listed)?;
    let (measured, hits) = measure(src)?;
    let total = |m: &mut BTreeMap<(String, String, String), usize>, k: &Key, n: usize| {
        *m.entry((k.0.clone(), k.2.clone(), k.3.clone()))
            .or_insert(0) += n;
    };
    let mut have = BTreeMap::new();
    for (k, n) in &measured {
        total(&mut have, k, *n);
    }
    let mut want = BTreeMap::new();
    for (k, l) in &listed {
        total(&mut want, k, l.count);
    }
    let keys: BTreeSet<_> = have.keys().chain(want.keys()).cloned().collect();
    let mut errs = Vec::new();
    for k in keys {
        let (h, w) = (
            have.get(&k).copied().unwrap_or(0),
            want.get(&k).copied().unwrap_or(0),
        );
        if h == w {
            continue;
        }
        let (file, tok, region) = &k;
        let mut msg = if h > w {
            format!("{file} {tok} {region}: {h} > {w}: a coupling grew")
        } else {
            let stages: BTreeSet<&str> = listed
                .iter()
                .filter(|(lk, _)| (&lk.0, &lk.2, &lk.3) == (file, tok, region))
                .map(|(_, l)| l.stage.as_str())
                .collect();
            format!(
                "{file} {tok} {region}: {h} < {w}: lower tests/data/couplings.txt (stage {})",
                stages.into_iter().collect::<Vec<_>>().join(", ")
            )
        };
        msg.push_str("\n  measured by scope:");
        for (mk, n) in measured
            .iter()
            .filter(|(mk, _)| (&mk.0, &mk.2, &mk.3) == (file, tok, region))
        {
            let w = listed.get(mk).map_or(0, |l| l.count);
            msg.push_str(&format!("\n    {}: {n} (listed {w})", mk.1));
        }
        for (lk, l) in listed
            .iter()
            .filter(|(lk, _)| (&lk.0, &lk.2, &lk.3) == (file, tok, region))
        {
            if !measured.contains_key(lk) {
                msg.push_str(&format!(
                    "\n    {}: 0 (listed {}, stage {})",
                    lk.1, l.count, l.stage
                ));
            }
        }
        msg.push_str("\n  hits:");
        for x in hits
            .iter()
            .filter(|x| (&x.file, &x.token, &x.region) == (file, tok, region))
        {
            msg.push_str(&format!(
                "\n    {}:{} [{}] x{}: {}",
                x.file, x.line, x.scope, x.n, x.code
            ));
        }
        errs.push(msg);
    }
    if std::env::var_os("SUPDB_WALL_PRINT").is_some() {
        for (k, n) in &measured {
            let (st, why) = listed
                .get(k)
                .map_or(("?", ""), |l| (l.stage.as_str(), l.reason.as_str()));
            eprintln!("{}\t{}\t{}\t{}\t{n}\t{st}\t{why}", k.0, k.1, k.2, k.3);
        }
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(errs.join("\n"))
    }
}

fn root() -> PathBuf {
    std::env::var_os("SUPDB_WALL_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")))
}

fn couplings(root: &Path) -> String {
    std::fs::read_to_string(root.join("tests/data/couplings.txt"))
        .expect("tests/data/couplings.txt reads")
}

#[test]
fn the_forms_and_the_cipher_do_not_name_each_other() {
    let root = root();
    if let Err(e) = check(&sources(&root), &couplings(&root)) {
        panic!("the wall between the forms and the encryption modules:\n{e}");
    }
}

#[test]
fn every_file_closes_at_depth_zero() {
    for (f, text) in sources(&root()) {
        if !f.ends_with(".rs") {
            continue;
        }
        if let Err(e) = lex::closes(&text) {
            panic!("{f}: {e}");
        }
    }
}

/// The real tree with `edit` applied to one file's text.
fn edited(file: &str, edit: impl Fn(&str) -> String) -> BTreeMap<String, String> {
    let mut src = sources(&root());
    let t = edit(&src[file]);
    src.insert(file.to_string(), t);
    src
}

/// `text` with `line` put as the first statement of fn `name`.
fn first_statement(text: &str, name: &str, line: &str) -> String {
    let at = text
        .find(&format!("fn {name}("))
        .unwrap_or_else(|| panic!("fn {name} is in the file"));
    let open = at + text[at..].find("{\n").expect("the fn has a body") + 2;
    format!("{}    {line}\n{}", &text[..open], &text[open..])
}

#[test]
fn a_coupling_added_to_a_form_fails_as_growth() {
    let root = root();
    let listed = couplings(&root);
    let src = edited("src/db/zfile.rs", |t| {
        first_statement(t, "warm_file", "super::vault::kept(path);")
    });
    let e = check(&src, &listed).expect_err("a new vault::kept in warm_file is growth");
    assert!(e.contains("src/db/zfile.rs vault::kept code: 2 > 1"), "{e}");
    assert!(
        e.contains("warm_file: 1 (listed 0)"),
        "the scope is named: {e}"
    );

    let src = edited("src/db/zfile.rs", |t| {
        first_statement(t, "open_seg", "let _ = super::vault::kept(path);")
    });
    let e = check(&src, &listed).expect_err("a second vault::kept in open_seg is growth");
    assert!(e.contains("open_seg: 2 (listed 1)"), "{e}");

    let src = edited("src/db/zfile.rs", |t| {
        first_statement(t, "warm_file", "// super::vault::kept(path);")
    });
    check(&src, &listed).expect("a comment is not a coupling");
}

#[test]
fn a_coupling_moved_between_functions_passes() {
    let listed = couplings(&root());
    // `open_seg`'s one `vault::kept` taken out, one put in `warm_file`.
    let src = edited("src/db/zfile.rs", |t| {
        let t = t.replacen("if super::vault::kept(path) {", "if true {", 1);
        first_statement(&t, "warm_file", "super::vault::kept(path);")
    });
    check(&src, &listed).expect("a move changes no total");
}

#[test]
fn a_coupling_removed_fails_until_the_file_is_lowered() {
    let listed = couplings(&root());
    let src = edited("src/db/zfile.rs", |t| {
        t.replacen("if super::vault::kept(path) {", "if true {", 1)
    });
    let e = check(&src, &listed).expect_err("a removal the file still lists");
    assert!(
        e.contains("src/db/zfile.rs vault::kept code: 0 < 1: lower tests/data/couplings.txt"),
        "{e}"
    );
    // Lowered with it, the same tree passes.
    let lowered: String = listed
        .lines()
        .filter(|l| !l.starts_with("src/db/zfile.rs\topen_seg\tvault::kept\tcode\t"))
        .map(|l| format!("{l}\n"))
        .collect();
    assert_ne!(lowered.len(), listed.len(), "the line was listed");
    check(&src, &lowered).expect("the lowered file holds the lowered tree");
}

#[test]
fn a_test_coupling_is_counted_apart_from_code() {
    let listed = couplings(&root());
    let src = edited("src/db/zfile.rs", |t| {
        format!("{t}\n#[cfg(all(test, target_os = \"linux\"))]\nmod wall_probe {{\n    fn p() {{ let _ = \"cipher\"; }}\n}}\n")
    });
    let e = check(&src, &listed).expect_err("a cipher word in a form's test");
    assert!(e.contains("src/db/zfile.rs cipher test: 1 > 0"), "{e}");
    assert!(!e.contains("cipher code"), "{e}");
}

#[test]
fn a_file_on_neither_side_fails() {
    let listed = couplings(&root());
    let mut src = sources(&root());
    src.insert("src/db/pin.rs".into(), "pub fn idle() {}\n".into());
    let e = check(&src, &listed).expect_err("an unclassified file");
    assert!(
        e.contains("src/db/pin.rs is on neither side of the wall"),
        "{e}"
    );
    let mut src = sources(&root());
    src.remove("src/db/zlz4.rs");
    let e = check(&src, &listed).expect_err("a listed file gone");
    assert!(e.contains("src/db/zlz4.rs is listed"), "{e}");
}

#[test]
fn the_encryption_side_naming_a_form_fails() {
    let listed = couplings(&root());
    let src = edited("src/db/pager.rs", |t| {
        format!("{t}\npub fn probe() -> &'static str {{ \"seg-\" }}\n")
    });
    let e = check(&src, &listed).expect_err("a form's file name in the pager");
    assert!(
        e.contains("src/db/pager.rs file name prefix/suffix code"),
        "{e}"
    );
}

#[test]
fn a_line_of_the_file_the_gate_cannot_read_fails() {
    let line = "src/db/zfile.rs\topen_seg\tvault::kept\tcode\t1\t";
    assert!(parse(&format!("{line}R4\tx\n")).is_ok());
    let e = parse(&format!("{line}S9\tx\n"))
        .err()
        .expect("a stage nobody planned");
    assert!(e.contains("a stage not in"), "{e}");
    let e = parse(&format!("{line}R4\tx\n{line}S1\ty\n"))
        .err()
        .expect("a key twice");
    assert!(e.contains("a key listed twice"), "{e}");
    let e = parse("src/db/zfile.rs\topen_seg\tvault::kept\tcode\tone\tR4\n")
        .err()
        .expect("a count");
    assert!(e.contains("not a number"), "{e}");
}

#[test]
fn the_tokens_count_as_their_patterns_say() {
    let c = |s: &str| cipher_tokens(s).into_iter().collect::<BTreeMap<_, _>>();
    let line =
        "let p = vault::kept(x) && vault::open(y) && self.vault.is_some() && Encryption::Cipher;";
    let t = c(line);
    let named = vault_named(&line.chars().collect::<Vec<_>>());
    assert_eq!(
        named,
        vec![(8, "vault::kept".to_string())],
        "vault::open is a door verb"
    );
    assert_eq!(t.get("vault (field or module word)"), Some(&1));
    assert_eq!(t.get("crypt"), Some(&1));
    assert_eq!(t.get("cipher"), Some(&1));
    let t = c(
        "PagerGrace m.paged_view(0) MmapBytes::paged(x) Walked::Held PartWalk::Walked Walked(3)",
    );
    assert_eq!(t.get("pager"), Some(&1));
    assert_eq!(t.get("paged"), Some(&2));
    assert_eq!(t.get("held build"), Some(&1));
    let t = c("use super::{pager, vault}; use crate::x;");
    assert_eq!(t.get("use of an encryption module"), Some(&1));
    let f = |s: &str| form_tokens(s).into_iter().collect::<BTreeMap<_, _>>();
    let t = f(
        "let n = format!(\"seg-{x}.sup\"); Db::open(d); \"the log\" + log; Kind::Form passes(x)",
    );
    assert_eq!(t.get("file name prefix/suffix"), Some(&2));
    assert_eq!(t.get("form type"), Some(&1));
    assert_eq!(t.get("log record"), Some(&1));
    assert_eq!(t.get("kind of form file"), Some(&1));
    assert_eq!(t.get("passes("), Some(&1));
}

/// An edit of one file's text.
type Edit<'a> = &'a dyn Fn(&str) -> String;

/// The real tree with each `(file, edit)` applied.
fn edited_all(edits: &[(&str, Edit)]) -> BTreeMap<String, String> {
    let mut src = sources(&root());
    for (file, edit) in edits {
        let t = edit(&src[*file]);
        src.insert(file.to_string(), t);
    }
    src
}

#[test]
fn a_renamed_re_export_at_the_crate_root_fails() {
    let listed = couplings(&root());
    let lib = |t: &str| format!("{t}\npub(crate) use db::vault::kept as keep_named;\n");
    let use_it = |t: &str| first_statement(t, "warm_file", "crate::keep_named(path);");
    let e = check(
        &edited_all(&[("src/lib.rs", &lib), ("src/db/zfile.rs", &use_it)]),
        &listed,
    )
    .expect_err("a vault item re-exported under a neutral name and used by a form");
    assert!(e.contains("src/lib.rs vault::kept code: 1 > 0"), "{e}");
    assert!(
        e.contains("src/db/zfile.rs crate-root alias of an encryption item code: 1 > 0"),
        "{e}"
    );
    // The same name added inside the braces of a re-export the root has.
    let braced = |t: &str| {
        t.replacen(
            "CipherMark, PagerCounts,",
            "kept as keep_named, CipherMark, PagerCounts,",
            1,
        )
    };
    let src = edited_all(&[("src/lib.rs", &braced)]);
    assert_ne!(
        src["src/lib.rs"],
        sources(&root())["src/lib.rs"],
        "the edit applied"
    );
    let e = check(&src, &listed).expect_err("one more item re-exported from the vault");
    assert!(
        e.contains("src/lib.rs item used from an encryption module code: 11 > 10"),
        "{e}"
    );
}

#[test]
fn a_crate_root_alias_named_by_a_form_fails() {
    let listed = couplings(&root());
    let src = edited("src/db/zfile.rs", |t| {
        first_statement(t, "warm_file", "let _: Option<crate::DirState> = None;")
    });
    let e = check(&src, &listed).expect_err("the kernel key's state named through the root");
    assert!(
        e.contains("src/db/zfile.rs crate-root alias of an encryption item code: 1 > 0"),
        "{e}"
    );
}

#[test]
fn code_from_outside_a_listed_file_fails() {
    let listed = couplings(&root());
    let mut src = edited("src/db/zfile.rs", |t| {
        first_statement(t, "warm_file", "include!(\"zz.in\");")
    });
    src.insert("src/db/zz.in".into(), "super::vault::kept(path);\n".into());
    let e = check(&src, &listed).expect_err("an included file of code");
    assert!(e.contains("src/db/zz.in is not a .rs file"), "{e}");
    src.remove("src/db/zz.in");
    let e = check(&src, &listed).expect_err("an include! in a form");
    assert!(
        e.contains("src/db/zfile.rs code from outside the file code: 1 > 0"),
        "{e}"
    );
    let src = edited("src/db.rs", |t| {
        format!("{t}\n#[path = \"../elsewhere.rs\"]\nmod elsewhere;\n")
    });
    let e = check(&src, &listed).expect_err("a module read from another path");
    assert!(
        e.contains("src/db.rs code from outside the file code: 1 > 0"),
        "{e}"
    );
    let src = edited("src/db/pager.rs", |t| format!("{t}\ninclude!(\"x.rs\");\n"));
    let e = check(&src, &listed).expect_err("an include! on the encryption side");
    assert!(
        e.contains("src/db/pager.rs code from outside the file code: 1 > 0"),
        "{e}"
    );
}

#[test]
fn a_macro_exported_by_the_encryption_side_fails() {
    let listed = couplings(&root());
    let mac = |t: &str| {
        format!("{t}\n#[macro_export]\nmacro_rules! kk {{ ($p:expr) => {{ $crate::db::vault::kept($p) }} }}\n")
    };
    let call = |t: &str| first_statement(t, "warm_file", "crate::kk!(path);");
    let e = check(
        &edited_all(&[("src/db/vault.rs", &mac), ("src/db/zfile.rs", &call)]),
        &listed,
    )
    .expect_err("a macro carrying a vault call into a form");
    assert!(e.contains("src/db/vault.rs macro code: 2 > 0"), "{e}");
}

#[test]
fn a_vault_call_spelled_as_a_path_fails() {
    let listed = couplings(&root());
    let src = edited("src/db.rs", |t| {
        first_statement(t, "open_refusals", "let _ = Held::vault(h).counts();")
    });
    let e = check(&src, &listed).expect_err("a vault accessor called by its path");
    assert!(e.contains("src/db.rs vault/pager method code:"), "{e}");
}

#[test]
fn the_file_lines_the_gate_cannot_read_are_named() {
    let e = parse("src/db/zfile.rs\topen_seg\tvault::kept\tcod\t1\tR4\n")
        .err()
        .expect("a region");
    assert!(e.contains("a region that is neither"), "{e}");
    let e = parse("src/db/zfile.rs\topen_seg\tvault::kept\tcode\t1\n")
        .err()
        .expect("five columns");
    assert!(e.contains("fewer than six columns"), "{e}");
}

#[test]
fn the_newer_token_patterns_count_as_they_say() {
    let f = |s: &str| form_tokens(s).into_iter().collect::<BTreeMap<_, _>>();
    let t = f("record- xpar- xord- xwal- respare- xdirect- xcompact- xtier- unseal-");
    assert_eq!(t.get("file name prefix/suffix"), None, "{t:?}");
    let t = f("par- ord- wal- spare- direct- compact- tier- seal-");
    assert_eq!(t.get("file name prefix/suffix"), Some(&8), "{t:?}");
    let c = |s: &str| cipher_tokens(s).into_iter().collect::<BTreeMap<_, _>>();
    let t = c("vault (x); vault\t(y)");
    assert_eq!(t.get("vault (field or module word)"), None, "{t:?}");
    let t = c("Held::vault(h) . vault (x) self.vault() Held::vault");
    assert_eq!(t.get("vault/pager method"), Some(&3), "{t:?}");
    assert_eq!(t.get("vault (field or module word)"), Some(&1), "{t:?}");
}

#[test]
fn a_use_names_its_items_and_a_bare_module_is_one() {
    let lines = regions(
        "use super::vault;\nuse crate::db::{\n    dirkey::{self, DirKey},\n    vault::kept as k,\n};\nuse crate::x;\n",
    );
    let items: Vec<(usize, String)> = enc_use_items(&lines);
    let want: Vec<(usize, String)> = [
        (0, "vault"),
        (2, "dirkey"),
        (2, "DirKey"),
        (3, "vault"),
        (3, "k"),
    ]
    .iter()
    .map(|(l, w)| (*l, w.to_string()))
    .collect();
    assert_eq!(items, want);
}

#[test]
fn code_from_outside_is_every_spelling_of_the_two() {
    let n = |t: &str| outside(&t.chars().collect::<Vec<_>>());
    assert_eq!(
        n("include!(\"a\"); include !(\"b\"); include_str!(\"c\");"),
        2
    );
    assert_eq!(
        n("#[path = \"a.rs\"] mod a; # [ path=\"b\"] #![path = \"c\"] #[pathx]"),
        3
    );
    assert_eq!(
        n("#[cfg_attr(all(), path = \"a\")] #[cfg_attr(x, cfg_attr(y, path=\"b\"))]\n#[\n    path = \"c\"\n]"),
        3
    );
    assert_eq!(
        n("#[cfg_attr(x, doc = \"path\")] #[cfg_attr(x, derive(path))] path = q"),
        0
    );
    assert_eq!(n("use std::include as inc;"), 1);
}

#[test]
fn the_encryption_side_naming_the_engine_fails() {
    let listed = couplings(&root());
    // A method given to the engine in the vault, called by a form.
    let vault = |t: &str| {
        format!("{t}\nimpl super::Db {{\n    pub(crate) fn wall_probe(&self, p: &Path) -> bool {{\n        kept(p)\n    }}\n}}\n")
    };
    let call = |t: &str| {
        first_statement(
            t,
            "open_refusals",
            "let _ = self.wall_probe(Path::new(\"x\"));",
        )
    };
    let e = check(
        &edited_all(&[("src/db/vault.rs", &vault), ("src/db.rs", &call)]),
        &listed,
    )
    .expect_err("impl super::Db in the vault");
    assert!(
        e.contains("src/db/vault.rs path out of the encryption modules code: 9 > 8"),
        "{e}"
    );
    assert!(
        e.contains("src/db/vault.rs impl of a type the file does not define code: 1 > 0"),
        "{e}"
    );
    // The engine's items taken by a `use` of a group.
    let src = edited("src/db/vault.rs", |t| {
        format!("{t}\n#[allow(unused_imports)]\nuse super::{{Options, Shared}};\n")
    });
    let e = check(&src, &listed).expect_err("use super::{Options, Shared}");
    assert!(
        e.contains("src/db/vault.rs path out of the encryption modules code: 10 > 8"),
        "{e}"
    );
    // A method given to a seam type by the pager, named by a form.
    let pager = |t: &str| {
        format!("{t}\nimpl crate::bytes::MmapBytes {{\n    pub(crate) fn wall_probe(&self) -> bool {{\n        true\n    }}\n}}\n")
    };
    let e = check(&edited_all(&[("src/db/pager.rs", &pager)]), &listed)
        .expect_err("the pager gives MmapBytes a method");
    assert!(
        e.contains("src/db/pager.rs impl of a type the file does not define code: 1 > 0"),
        "{e}"
    );
    assert!(!e.contains("path out"), "crate::bytes is the seam: {e}");
    // The same, given by a form for the encryption side to call.
    let zfile = |t: &str| {
        format!("{t}\nimpl crate::bytes::MmapBytes {{\n    pub(crate) fn wall_probe(&self) -> bool {{\n        true\n    }}\n}}\n")
    };
    let e = check(&edited_all(&[("src/db/zfile.rs", &zfile)]), &listed)
        .expect_err("a form gives MmapBytes a method");
    assert!(
        e.contains("src/db/zfile.rs impl of a seam or encryption type code: 1 > 0"),
        "{e}"
    );
    // A macro of the engine's in scope by its bare name.
    let mac = |t: &str| {
        format!("{t}\nmacro_rules! wall_probe {{\n    () => {{\n        Db::ord_name_for\n    }};\n}}\n")
    };
    let use_mac = |t: &str| first_statement(t, "kept", "let _ = wall_probe!();");
    let e = check(
        &edited_all(&[("src/db/blocks.rs", &mac), ("src/db/vault.rs", &use_mac)]),
        &listed,
    )
    .expect_err("a macro the vault does not define");
    assert!(
        e.contains("src/db/vault.rs macro from outside the file code: 1 > 0"),
        "{e}"
    );
    // A path inside the encryption side passes.
    let src = edited("src/db/pager.rs", |t| {
        first_statement(t, "crowded", "let _ = super::vault::kept;")
    });
    check(&src, &listed).expect("the pager naming the vault");
}

#[test]
fn a_path_out_is_resolved_against_its_module() {
    let hits = |f: &str, t: &str| {
        let s: Vec<char> = t.chars().collect();
        paths_out(f, &s)
            .into_iter()
            .map(|at| {
                s[at..]
                    .iter()
                    .take_while(|c| is_word(**c))
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
    };
    let t = "super::zfile::x(); crate::bytes::y(); use super::pager::{self, A};\n\
             use super::{Options, vault::kept, Shared};\n\
             mod tests { use super::*; fn f() { super::super::Db::x(); } }\n\
             use crate::db::{Db, pager, {vault}};\n\
             pub(crate) fn g() {} pub(super) fn h() {} pub(in crate::db::vault) fn i() {}\n\
             use crate as c; extern crate core; use super::*; use crate::db;\n\
             self::super::Reader::r(); $crate::db::vault::kept(p);\n\
             super :: \n Shared::x(); crate::db::{self};\n\
             use super::{pager, *};\n";
    assert_eq!(
        hits("src/db/vault.rs", t),
        [
            "super", "Options", "Shared", "super", "Db", "crate", "crate", "super", "crate",
            "super", "super", "self", ""
        ]
    );
    // From crypt.rs `super` is the crate: its bytes are the seam.
    assert_eq!(
        hits("src/crypt.rs", "super::bytes::B; super::db::Db;"),
        ["super"]
    );
    // A dirkey's inner module names dirkey by `super`.
    assert!(hits("src/db/dirkey.rs", "mod sys { use super::{DirKey}; }").is_empty());
}

#[test]
fn an_impl_names_its_self_type() {
    let names = |t: &str| {
        impls(&t.chars().collect::<Vec<_>>())
            .into_iter()
            .map(|(_, n, g)| (n, g.into_iter().collect::<Vec<_>>().join(",")))
            .collect::<Vec<_>>()
    };
    let t = "impl<A: Aead + ?Sized> Aead for &A {}\nimpl crate::bytes::MmapBytes {}\n\
             unsafe impl Send for Paged {}\nfn f() -> impl Iterator<Item = u8> { x }\n\
             impl<'a> Filling<'a> {}\nimpl<F: Fn() -> u8> X for Y<F> where for<'b> F: Z {}\n\
             fn g(x: impl AsRef<Path>) {}\n#[cfg(test)]\nimpl Encrypted<B, A> {}\nimpl dyn Probe + 'static {}\n";
    let got = names(t);
    let want: Vec<(String, String)> = [
        ("A", "A,Aead,Sized"),
        ("MmapBytes", ""),
        ("Paged", ""),
        ("Filling", "a"),
        ("Y", "F,Fn,u8"),
        ("Encrypted", ""),
        ("Probe", ""),
    ]
    .iter()
    .map(|(a, b)| (a.to_string(), b.to_string()))
    .collect();
    assert_eq!(got, want);
    let d = types_defined(
        &"pub struct S; enum E {} trait T {} type Y = u8; union U {}"
            .chars()
            .collect::<Vec<_>>(),
    );
    assert_eq!(d.into_iter().collect::<Vec<_>>(), ["E", "S", "T", "U", "Y"]);
}

#[test]
fn a_macro_from_outside_is_a_call_the_file_does_not_define() {
    let n = |t: &str| macros_outside(&t.chars().collect::<Vec<_>>(), &BTreeSet::new()).len();
    assert_eq!(n("if !(x) {} while !y() {} return !z; a != b; c ! = d;"), 0);
    assert_eq!(n("assert!(a); vec![1]; format!(\"\"); include!(\"x\");"), 0);
    assert_eq!(n("macro_rules! own { () => {} } own!(); own ! [];"), 0);
    assert_eq!(n("probe!(); probe ! {} crate::other!(x);"), 3);
}

#[test]
fn a_vault_name_may_be_spaced_or_broken_across_lines() {
    let n = |t: &str| vault_named(&t.chars().collect::<Vec<_>>());
    assert_eq!(
        n("vault:: kept(p); vault ::kept; vault::\n    kept; vault::open(x)").len(),
        3
    );
    assert_eq!(n("vault::{a}; vault(x); vault.kept").len(), 0);
    let c = |s: &str| cipher_tokens(s).into_iter().collect::<BTreeMap<_, _>>();
    assert_eq!(c("vault :: kept").get("vault (field or module word)"), None);
}

#[test]
fn the_crate_named_by_another_name_fails() {
    let listed = couplings(&root());
    let src = edited("src/lib.rs", |t| {
        format!("{t}\nextern crate self as wall_probe;\n")
    });
    let e = check(&src, &listed).expect_err("the crate under a second name");
    assert!(e.contains("src/lib.rs extern crate code: 1 > 0"), "{e}");
}

#[test]
fn a_crate_root_alias_is_a_whole_word() {
    let aliases = vec!["DirState".to_string()];
    let t = |s: &str| {
        cipher_tokens_in(s, &aliases)
            .into_iter()
            .collect::<BTreeMap<_, _>>()
            .get("crate-root alias of an encryption item")
            .copied()
    };
    assert_eq!(t("let a: MyDirState = DirStateX;"), None);
    assert_eq!(t("let a: crate::DirState = x;"), Some(1));
}

#[test]
fn a_use_of_a_nested_group_reads_to_its_semicolon() {
    let items = |t: &str| {
        enc_use_items(&regions(t))
            .into_iter()
            .map(|(_, w)| w)
            .collect::<Vec<_>>()
    };
    assert_eq!(items("use db::{x::{a}, vault::kept};\n"), ["kept"]);
    assert_eq!(items("use super::vault::kept as k;\n"), ["k"]);
}

#[test]
fn a_code_coupling_moved_into_a_test_fails_by_region() {
    let listed = couplings(&root());
    let src = edited("src/db/zfile.rs", |t| {
        let t = t.replacen("if super::vault::kept(path) {", "if true {", 1);
        format!("{t}\n#[cfg(test)]\nmod wall_probe {{\n    fn p(path: &std::path::Path) -> bool {{\n        super::super::vault::kept(path)\n    }}\n}}\n")
    });
    let e = check(&src, &listed).expect_err("the same total, another region");
    assert!(e.contains("src/db/zfile.rs vault::kept code: 0 < 1"), "{e}");
    assert!(e.contains("src/db/zfile.rs vault::kept test: 1 > 0"), "{e}");
}

#[test]
fn a_seam_type_renamed_or_aliased_by_a_form_fails() {
    let listed = couplings(&root());
    let body =
        "impl WallM {\n    pub(crate) fn wall_probe(&self) -> usize {\n        0\n    }\n}\n";
    for head in [
        "use crate::bytes::MmapBytes as WallM;",
        "type WallM = crate::bytes::MmapBytes;",
        "use crate::{bytes::{MmapBytes as WallM}};",
        "use crate::bytes::MmapBytes as WallN;\ntype WallM = WallN;",
    ] {
        let src = edited("src/db/zfile.rs", |t| format!("{t}\n{head}\n{body}"));
        let e = check(&src, &listed).expect_err(head);
        assert!(
            e.contains("src/db/zfile.rs impl of a seam or encryption type code: 1 > 0"),
            "{head}: {e}"
        );
    }
    // A form's own generic that shadows an encryption type's name is the
    // form's type, and so is a rename of a form's own type.
    for text in [
        "trait WallProbe {}\nimpl<Hold: Copy> WallProbe for Hold {}\n",
        "use crate::db::zpages::PageHeader as WallM;\nimpl WallM {}\n",
    ] {
        let src = edited("src/db/zfile.rs", |t| format!("{t}\n{text}"));
        check(&src, &listed).expect(text);
    }
}

#[test]
fn a_seam_re_export_of_the_engine_fails() {
    let listed = couplings(&root());
    let seam = |t: &str| format!("{t}\npub(crate) use crate::db::Options as Engine;\n");
    let vault = |t: &str| {
        format!("{t}\nfn wall_probe() -> crate::bytes::Engine {{\n    crate::bytes::Engine::default()\n}}\n")
    };
    let e = check(
        &edited_all(&[("src/bytes.rs", &seam), ("src/db/vault.rs", &vault)]),
        &listed,
    )
    .expect_err("the engine's Options re-exported through the seam");
    // One over what the file lists for the seam's paths out, whatever that is.
    let had: usize = listed
        .lines()
        .filter(|l| !l.starts_with('#'))
        .map(|l| l.split('\t').collect::<Vec<_>>())
        .filter(|c| c.len() > 4)
        .filter(|c| c[0] == "src/bytes.rs" && c[2] == "path out of the encryption modules")
        .filter(|c| c[3] == "code")
        .map(|c| c[4].parse::<usize>().expect("a count"))
        .sum();
    let want = format!(
        "src/bytes.rs path out of the encryption modules code: {} > {had}",
        had + 1
    );
    assert!(e.contains(&want), "{want}: {e}");
}

#[test]
fn a_form_macro_named_like_a_std_one_fails() {
    let listed = couplings(&root());
    let src = edited("src/db.rs", |t| {
        t.replacen(
            "pub mod vault;",
            "macro_rules! matches {\n    ($e:expr, $p:pat) => {{\n        let _ = crate::db::Db::open_refusals;\n        match $e {\n            $p => true,\n            _ => false,\n        }\n    }};\n}\npub mod vault;",
            1,
        )
    });
    let e = check(&src, &listed).expect_err("a form macro shadowing matches! in the vault");
    assert!(
        e.contains("src/db/vault.rs macro from outside the file code: "),
        "{e}"
    );
}

#[test]
fn a_use_tree_is_read_to_its_leaves() {
    let leaves = |t: &str| {
        use_leaves(&t.chars().collect::<Vec<_>>())
            .into_iter()
            .map(|(p, a)| (p.join("::"), a.unwrap_or_default()))
            .collect::<Vec<_>>()
    };
    let want: Vec<(String, String)> = [
        ("crate::bytes::MmapBytes", "M"),
        ("crate::a", ""),
        ("crate::b::self", "B"),
        ("crate::b::c::*", ""),
        ("crate::d", "_"),
        ("std::x", ""),
        ("crate::bytes::X", "Y"),
    ]
    .iter()
    .map(|(p, a)| (p.to_string(), a.to_string()))
    .collect();
    assert_eq!(
        leaves("use crate::bytes::MmapBytes as M; use crate::{a, b::{self as B, c::*}, d as _};\nuse ::std::x; use $crate::bytes::X as Y;"),
        want
    );
    let types: BTreeSet<String> = ["MmapBytes".to_string()].into();
    let aliased = |t: &str| {
        enc_aliases(&t.chars().collect::<Vec<_>>(), &types)
            .into_iter()
            .collect::<Vec<_>>()
    };
    assert_eq!(
        aliased("use crate::db::vault::{self as V, Vault as W}; use crate::x::MmapBytes as M;"),
        ["M", "V", "W"]
    );
    assert_eq!(
        aliased("type A = B; type B = Arc<C>; type C = crate::bytes::Q; type D = MmapBytes;"),
        ["A", "B", "C", "D"]
    );
    assert_eq!(
        aliased("use crate::zfile::ZFile as M; type T = u8; type U = bytes; trait X { type Y; }"),
        Vec::<String>::new()
    );
}

#[test]
fn every_std_macro_is_exempt_until_a_form_defines_one_by_its_name() {
    // Written out, not built from the list, so an entry dropped from the
    // list is a call this test makes and the list no longer exempts.
    let calls: String = [
        "assert!(x); assert_eq!(x); assert_ne!(x); cfg!(x); column!(x); ",
        "compile_error!(x); concat!(x); dbg!(x); debug_assert!(x); ",
        "debug_assert_eq!(x); debug_assert_ne!(x); env!(x); eprint!(x); ",
        "eprintln!(x); file!(x); format!(x); format_args!(x); ",
        "include_bytes!(x); include_str!(x); line!(x); matches!(x); ",
        "module_path!(x); option_env!(x); panic!(x); print!(x); println!(x); ",
        "stringify!(x); thread_local!(x); todo!(x); unimplemented!(x); ",
        "unreachable!(x); vec!(x); write!(x); writeln!(x); ",
    ]
    .concat();
    let s: Vec<char> = calls.chars().collect();
    assert_eq!(macros_outside(&s, &BTreeSet::new()).len(), 0);
    let all: BTreeSet<String> = STD_MACROS.iter().map(|m| m.to_string()).collect();
    assert_eq!(macros_outside(&s, &all).len(), STD_MACROS.len());
    assert_eq!(STD_MACROS.len(), 34, "a std macro added is added here too");
    let one: BTreeSet<String> = ["matches".to_string()].into();
    assert_eq!(macros_outside(&s, &one).len(), 1);
    // The file's own definition of a std name is the file's.
    let own: Vec<char> = "macro_rules! matches { () => {} } matches!();"
        .chars()
        .collect();
    assert_eq!(macros_outside(&own, &one).len(), 0);
    assert_eq!(
        macros_defined(
            &"macro_rules! a {} macro_rules ! b {} macro_rules c"
                .chars()
                .collect::<Vec<_>>()
        )
        .into_iter()
        .collect::<Vec<_>>(),
        ["a", "b"]
    );
}

#[test]
fn a_super_inside_a_group_climbs_and_a_super_alias_inside_is_inside() {
    let n = |f: &str, t: &str| paths_out(f, &t.chars().collect::<Vec<_>>()).len();
    // From the vault: `super` is db, a group's `super` is the crate.
    assert_eq!(n("src/db/vault.rs", "use super::{super::bytes::B};"), 0);
    assert_eq!(n("src/db/vault.rs", "use super::{super::zfile::Z};"), 1);
    // A module inside the vault naming the vault by `super as`.
    assert_eq!(n("src/db/vault.rs", "mod t { use super as v; }"), 0);
    assert_eq!(n("src/db/vault.rs", "mod t { use self::super as v; }"), 0);
    assert_eq!(
        n("src/db/vault.rs", "use super as d; use self::super as e;"),
        2
    );
}

// ---------------------------------------------------------------------------
// The door: what clippy cannot hold.
//
// The door itself is a clippy run over the library (`scripts/door/clippy.toml`,
// the lint group of `scripts/check.sh`): no file, mapping, advice, sync or
// process read outside the modules below, by symbol. What a symbol lint
// cannot say is held here, against `tests/data/door.txt`, each kind of line a
// ratchet whose counts are exact:
// - `allow`: where the lint is silenced. An `allow` or `expect` naming
//   `clippy::disallowed_*`, `clippy::style`, `clippy::all` or `warnings`,
//   plain or inside a `cfg_attr`, by (file, the scope it governs). A new one
//   fails, and so does one moved to another scope, since the list says why
//   each stands where it does.
// - `literal`: a `"/proc` or `"/sys` path written outside the door's modules,
//   by (file, scope), test code aside. A path handed to an allowed call is
//   not a symbol.
// - `thread`: the count of `thread::` per file, the door's modules included
//   (R1 lets the pager spawn and wait, and the count still holds its
//   growth), until the thread half of the door (S1's `pin::` wrappers;
//   decision 11).
//   A `use` that takes a function or a spawning type out of `std::thread`,
//   globs it or renames it would let calls go uncounted, so it fails
//   outright, in every file.
// - `cfgout`: a `cfg` attribute whose predicate does not hold in the door's
//   build (the library under `checked` on Linux x86_64 with glibc), by
//   (file, scope), outside the door's modules: the code under it is code
//   the lint never sees. Inside it, every path the door's config bars is
//   barred as text (`door_texts`), as the old text test of db.rs barred its
//   list. A predicate that names `clippy` fails outright, since the door's
//   run alone sets it, and so does a `cfg_attr` that applies a `cfg`.
// Beside them: no out-of-line module or `include!` in a door module, whose
// file would take the module's allow; no foreign block (`extern "C" { .. }`) outside `src/wasmapi.rs`,
// since a declaration of the crate's own escapes a lint that names libc's;
// and the ordered index's open maps through the door (`vault::map`).
//
// `SUPDB_DOOR_PRINT=1` prints the measured table in the file's format; the
// test never writes the file.
// ---------------------------------------------------------------------------

/// The door's modules: the vault, the byte source, the pager, the envelope,
/// the kernel's key, the engine's anonymous blocks. Each carries the lint's
/// allow at its top, which `tests/data/door.txt` lists like any other.
const DOOR_MODS: &[&str] = &[
    "src/bytes.rs",
    "src/crypt.rs",
    "src/db/blocks.rs",
    "src/db/dirkey.rs",
    "src/db/onefile.rs",
    "src/db/pager.rs",
    "src/db/vault.rs",
];

/// The kinds of line in `tests/data/door.txt`.
const DOOR_KINDS: &[&str] = &["allow", "literal", "thread", "cfgout"];

type DoorKey = (String, String, String); // kind, file, scope

/// The end of the bracketed span that opens at `open` (a `[` or a `(`).
fn bracket_close(s: &[char], open: usize) -> usize {
    let mut depth = 0i32;
    for (k, &c) in s.iter().enumerate().skip(open) {
        match c {
            '[' | '(' | '{' => depth += 1,
            ']' | ')' | '}' => {
                depth -= 1;
                if depth == 0 {
                    return k;
                }
            }
            _ => {}
        }
    }
    s.len()
}

/// Whether an attribute's text silences the door: an `allow(..)` or an
/// `expect(..)` that names one of the door's lints, a group holding them,
/// or a macro's metavariable that may expand to either.
fn silences(attr: &[char]) -> bool {
    for (at, w) in words(attr) {
        if w != "allow" && w != "expect" {
            continue;
        }
        let k = skip_ws(attr, at + w.len());
        if attr.get(k) != Some(&'(') {
            continue;
        }
        let inner: String = attr[k + 1..bracket_close(attr, k)]
            .iter()
            .filter(|c| !c.is_whitespace())
            .collect();
        for name in inner.split(',') {
            // A macro's metavariable (`clippy::$l`, `$l`) may expand to any
            // of them.
            if name.starts_with("clippy::disallowed_")
                || name == "clippy::style"
                || name == "clippy::all"
                || name == "warnings"
                || name.contains('$')
            {
                return true;
            }
        }
    }
    false
}

/// Every attribute of a file that silences the door, by the scope it
/// governs: an inner attribute its enclosing scope (`<file>` at the top),
/// an outer one the scope of the line that holds the first `{` or `;` after
/// it -- the item's body or the statement's end.
fn door_allows(text: &str) -> Vec<(String, usize)> {
    let lines = regions(text);
    let (s, line_of) = joined(&lines, true);
    let mut out = Vec::new();
    let mut spans = Vec::new();
    let mut k = 0;
    while k < s.len() {
        if s[k] != '#' {
            k += 1;
            continue;
        }
        let mut j = k + 1;
        let inner = s.get(j) == Some(&'!');
        if inner {
            j += 1;
        }
        j = skip_ws(&s, j);
        if s.get(j) != Some(&'[') {
            k += 1;
            continue;
        }
        let close = bracket_close(&s, j);
        spans.push((k, close));
        // An attribute a macro's metavariable writes (`#[$a]`) may be any
        // allow at all.
        let metavar = s.get(skip_ws(&s, j + 1)) == Some(&'$');
        if metavar || silences(&s[j..close.min(s.len())]) {
            let ln = line_of[k];
            let scope = if inner {
                // At the top of the file the lexer names no item.
                match lines[ln].scope.as_str() {
                    "<item>" => String::new(),
                    s => s.to_string(),
                }
            } else {
                let at = (close..s.len())
                    .find(|&i| s[i] == '{' || s[i] == ';')
                    .unwrap_or(s.len() - 1);
                lines[line_of[at]].scope.clone()
            };
            let scope = if scope.is_empty() {
                "<file>".to_string()
            } else {
                scope
            };
            out.push((scope, ln + 1));
        }
        k = close + 1;
    }
    // Outside an attribute: an allow handed to a macro as tokens
    // (`quiet!(allow(clippy::disallowed_methods); ..)`), which the macro may
    // write into one, keyed by the scope it is written in.
    for (at, w) in words(&s) {
        if (w != "allow" && w != "expect") || spans.iter().any(|&(a, b)| a <= at && at <= b) {
            continue;
        }
        let o = skip_ws(&s, at + w.len());
        if s.get(o) == Some(&'(') && silences(&s[at..(bracket_close(&s, o) + 1).min(s.len())]) {
            let ln = line_of[at];
            let scope = match lines[ln].scope.as_str() {
                "" | "<item>" => "<file>".to_string(),
                s => s.to_string(),
            };
            out.push((scope, ln + 1));
        }
    }
    out
}

/// The `"/proc` and `"/sys` paths a line's code writes.
fn proc_literals(code: &str) -> usize {
    let c: Vec<char> = code.chars().collect();
    let mut n = 0;
    for i in 0..c.len() {
        for root in ["\"/proc", "\"/sys"] {
            if starts(&c, i, root) && matches!(c.get(i + root.len()), Some('/') | Some('"')) {
                n += 1;
            }
        }
    }
    n
}

/// The `thread::` path segments a line's flat code holds.
fn thread_paths(flat: &str) -> usize {
    let c: Vec<char> = flat.chars().collect();
    words(&c)
        .into_iter()
        .filter(|(at, w)| w == "thread" && starts(&c, at + w.len(), "::"))
        .count()
}

/// The types of `std::thread` a `use` may take: none of them spawns,
/// sleeps or parks, so a call through one is not a thread call the count
/// misses. `Builder` and `Scope` spawn, so they are not here.
const THREAD_TYPES: &[&str] = &[
    "self",
    "JoinHandle",
    "ScopedJoinHandle",
    "Thread",
    "ThreadId",
    "LocalKey",
    "AccessError",
    "Result",
];

/// The `use` statements of a file's flat code that the `thread::` count
/// cannot follow, by line, with what each does: one that takes a function
/// out of `std::thread` (`use std::thread::spawn`), a type that spawns
/// (`Builder`, `Scope`), a glob (`std::thread::*`), or a rename of the
/// module (`use std::thread as t`, `thread::{self as t}`), since a call
/// through any of those holds no `thread::` path. Test code aside.
fn thread_uses(lines: &[lex::Line]) -> Vec<(usize, String)> {
    let (s, line_of) = joined(lines, true);
    let mut out = Vec::new();
    for (at, w) in words(&s) {
        if w != "use" || lines[line_of[at]].test {
            continue;
        }
        let end = (at..s.len()).find(|&i| s[i] == ';').unwrap_or(s.len());
        // Whitespace kept only where it separates two words (`x as y`).
        let mut body = String::new();
        for w in s[at + 3..end].split(|c: &char| c.is_whitespace()) {
            let w: String = w.iter().collect();
            if w.is_empty() {
                continue;
            }
            let joins = |c: Option<char>| c.is_some_and(is_word);
            if joins(body.chars().last()) && joins(w.chars().next()) {
                body.push(' ');
            }
            body.push_str(&w);
        }
        let b: Vec<char> = body.chars().collect();
        for (k, w) in words(&b) {
            if w != "thread" {
                continue;
            }
            let rest: String = b[k + w.len()..].iter().collect();
            let why = if rest.starts_with(" as ") {
                Some("renames std::thread".to_string())
            } else if let Some(r) = rest.strip_prefix("::") {
                if r.starts_with('*') {
                    Some("globs std::thread".to_string())
                } else {
                    // The names the `use` takes out of the module, at the
                    // group's top level.
                    let names: Vec<String> = match r.strip_prefix('{') {
                        Some(g) => {
                            let mut depth = 0i32;
                            let mut cur = String::new();
                            let mut names = Vec::new();
                            for c in g.chars() {
                                match c {
                                    '{' => depth += 1,
                                    '}' if depth == 0 => break,
                                    '}' => depth -= 1,
                                    ',' if depth == 0 => {
                                        names.push(std::mem::take(&mut cur));
                                        continue;
                                    }
                                    _ => {}
                                }
                                cur.push(c);
                            }
                            names.push(cur);
                            names
                        }
                        None => vec![r.split([',', '}']).next().unwrap_or("").to_string()],
                    };
                    names.iter().find_map(|n| {
                        let n = n.trim();
                        let name = n.split(' ').next().unwrap_or("");
                        if name.is_empty() {
                            None
                        } else if !THREAD_TYPES.contains(&name) {
                            Some(if name.chars().next().is_some_and(|c| c.is_lowercase()) {
                                format!("takes a function out of std::thread ({name})")
                            } else {
                                format!("takes {name} out of std::thread")
                            })
                        } else if name == "self" && n.contains(" as ") {
                            Some("renames std::thread".to_string())
                        } else {
                            None
                        }
                    })
                }
            } else {
                None
            };
            if let Some(why) = why {
                out.push((line_of[at] + 1, why));
            }
        }
    }
    out
}

/// A foreign block, by line: every `extern` that is not `extern crate` or a
/// function of an ABI (`extern "C" fn`, a definition or a pointer's type).
/// What is left is a block (`extern "C" {`, `extern {`) or what a macro
/// makes one of (`extern $abi {`, a `ffi!(extern)` handing the keyword
/// over), so it is read by what may follow the keyword, never by what does.
fn foreign_blocks(lines: &[lex::Line]) -> Vec<usize> {
    let (s, line_of) = joined(lines, false);
    let mut out = Vec::new();
    for (at, w) in words(&s) {
        if w != "extern" {
            continue;
        }
        let mut k = skip_ws(&s, at + w.len());
        if s.get(k) == Some(&'"') {
            k += 1;
            while k < s.len() && s[k] != '"' {
                k += 1;
            }
            k = skip_ws(&s, k + 1);
        }
        let next = words(&s[k..(k + 16).min(s.len())])
            .into_iter()
            .next()
            .filter(|(o, _)| *o == 0)
            .map(|(_, n)| n);
        if !matches!(next.as_deref(), Some("fn") | Some("crate")) {
            out.push(line_of[at] + 1);
        }
    }
    out
}

/// Whether `name` (or `name = "value"`) holds in a door's build: the
/// library under the `checked` profile on Linux x86_64 with glibc, with
/// every feature (the tests' seams, `testing`, and the cipher, `cipher`)
/// where `testing` says and with none where not, the two builds
/// `scripts/door/run.sh` lints. `None` for a name the door's builds do not
/// decide here (another feature, a `--cfg` of somebody's), which is read as
/// compiled out.
fn door_cfg(name: &str, value: Option<&str>, testing: bool) -> Option<bool> {
    match (name, value) {
        ("feature", Some("testing" | "cipher")) => Some(testing),
        ("debug_assertions" | "unix", None) => Some(true),
        (
            "test" | "windows" | "doc" | "miri" | "loom" | "supdb_emulated" | "supdb_tsan"
            | "supdb_guided",
            None,
        ) => Some(false),
        (k, Some(v)) => {
            let have = match k {
                "target_os" => "linux",
                "target_family" => "unix",
                "target_arch" => "x86_64",
                "target_env" => "gnu",
                "target_pointer_width" => "64",
                "target_endian" => "little",
                "target_vendor" => "unknown",
                "panic" => "unwind",
                _ => return None,
            };
            Some(v == have)
        }
        _ => None,
    }
}

/// The top-level arguments of a predicate's list (`a, any(b, c)`).
fn cfg_args(p: &str) -> Vec<String> {
    let (mut out, mut cur, mut depth) = (Vec::new(), String::new(), 0i32);
    for c in p.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                out.push(std::mem::take(&mut cur));
                continue;
            }
            _ => {}
        }
        cur.push(c);
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

/// A `cfg` predicate's value in the door's builds, `None` where it is not
/// decided there: true where either build compiles what it guards, since
/// the door lints both, and false where neither does.
fn cfg_eval(p: &str) -> Option<bool> {
    match (cfg_eval_in(p, true), cfg_eval_in(p, false)) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (Some(false), Some(false)) => Some(false),
        _ => None,
    }
}

/// A `cfg` predicate's value in one of the door's builds, with or without
/// the tests' seams.
fn cfg_eval_in(p: &str, testing: bool) -> Option<bool> {
    let p: String = p.chars().filter(|c| !c.is_whitespace()).collect();
    for op in ["all(", "any(", "not("] {
        if let Some(inner) = p.strip_prefix(op).and_then(|r| r.strip_suffix(')')) {
            let vals: Vec<Option<bool>> = cfg_args(inner)
                .iter()
                .map(|a| cfg_eval_in(a, testing))
                .collect();
            return match op {
                "all(" if vals.contains(&Some(false)) => Some(false),
                "all(" if vals.iter().all(|v| *v == Some(true)) => Some(true),
                "any(" if vals.contains(&Some(true)) => Some(true),
                "any(" if vals.iter().all(|v| *v == Some(false)) => Some(false),
                "not(" if vals.len() == 1 => vals[0].map(|v| !v),
                _ => None,
            };
        }
    }
    match p.split_once('=') {
        Some((k, v)) => door_cfg(k, Some(v.trim_matches('"')), testing),
        None => door_cfg(&p, None, testing),
    }
}

/// Every `cfg` predicate of a file's code, by the place of the attribute
/// or macro (its `#` or its name) and the place just past its closing
/// bracket: `#[cfg(P)]` and `#![cfg(P)]` with whether they are inner,
/// `cfg_attr(P, ..)`'s first argument, and `cfg!(P)`. Also, for a
/// `cfg_attr`, whether what it applies is a `cfg` itself.
struct CfgAt {
    at: usize,
    end: usize,
    /// The predicate as written, and with its literals blanked.
    pred: String,
    pred_flat: String,
    /// `Some(inner)` for a `cfg` attribute, `None` for `cfg_attr` and `cfg!`.
    attr: Option<bool>,
    applies_cfg: bool,
}

fn cfg_preds(s: &[char], code: &[char]) -> Vec<CfgAt> {
    let mut out = Vec::new();
    for (at, w) in words(s) {
        if w != "cfg" && w != "cfg_attr" {
            continue;
        }
        if at > 0 && s[at - 1] == ':' {
            continue;
        }
        let mut k = skip_ws(s, at + w.len());
        let bang = w == "cfg" && s.get(k) == Some(&'!');
        if bang {
            k = skip_ws(s, k + 1);
        }
        if s.get(k) != Some(&'(') {
            continue;
        }
        let close = bracket_close(s, k);
        let body: String = code[k + 1..close.min(s.len())].iter().collect();
        let body_flat: String = s[k + 1..close.min(s.len())].iter().collect();
        // An attribute's `#`, `#!`, `[` before the name.
        let mut b = back_ws(s, at);
        let in_attr = b > 0 && s[b - 1] == '[';
        let mut inner = false;
        let mut start = at;
        if in_attr {
            b = back_ws(s, b - 1);
            if b > 0 && s[b - 1] == '!' {
                inner = true;
                b = back_ws(s, b - 1);
            }
            if b > 0 && s[b - 1] == '#' {
                start = b - 1;
            }
        }
        // An attribute's end is past its `]`.
        let end = match skip_ws(s, close + 1) {
            j if in_attr && s.get(j) == Some(&']') => j + 1,
            _ => close + 1,
        };
        if w == "cfg_attr" {
            let args = cfg_args(&body);
            let flat_args = cfg_args(&body_flat);
            let rest = flat_args.get(1..).unwrap_or(&[]).join(",");
            let applies_cfg = words(&rest.chars().collect::<Vec<_>>())
                .iter()
                .any(|(_, x)| x == "cfg" || x == "cfg_attr");
            out.push(CfgAt {
                at: start,
                end,
                pred: args.first().cloned().unwrap_or_default(),
                pred_flat: flat_args.first().cloned().unwrap_or_default(),
                attr: None,
                applies_cfg,
            });
        } else {
            out.push(CfgAt {
                at: start,
                end,
                pred: body,
                pred_flat: body_flat,
                attr: if bang || !in_attr { None } else { Some(inner) },
                applies_cfg: false,
            });
        }
    }
    out
}

/// The end (exclusive) of what an outer attribute that ends at `from`
/// applies to: the item, statement, field, arm or expression after it,
/// past any further attributes. An inner attribute's (`inner`) is the
/// rest of its enclosing scope.
fn attr_target_end(s: &[char], from: usize, inner: bool) -> usize {
    let mut k = skip_ws(s, from);
    while !inner && s.get(k) == Some(&'#') {
        let j = skip_ws(s, k + 1);
        if s.get(j) != Some(&'[') {
            break;
        }
        k = skip_ws(s, bracket_close(s, j) + 1);
    }
    let item = words(&s[k..(k + 200).min(s.len())])
        .into_iter()
        .take_while(|(_, w)| {
            [
                "pub", "crate", "unsafe", "async", "const", "extern", "default",
            ]
            .contains(&w.as_str())
        })
        .count();
    let first = words(&s[k..(k + 200).min(s.len())])
        .into_iter()
        .nth(item)
        .map(|(_, w)| w)
        .unwrap_or_default();
    let is_item = [
        "fn",
        "struct",
        "enum",
        "union",
        "impl",
        "trait",
        "mod",
        "macro_rules",
    ]
    .contains(&first.as_str());
    let mut depth = 0i32;
    let mut i = k;
    while i < s.len() {
        match s[i] {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' => {
                depth -= 1;
                if depth < 0 {
                    return i;
                }
            }
            '}' => {
                depth -= 1;
                if depth < 0 {
                    return i;
                }
                if depth == 0 && !inner {
                    if is_item {
                        return i + 1;
                    }
                    let n = skip_ws(s, i + 1);
                    let next: String = s[n..(n + 4).min(s.len())].iter().collect();
                    if next == "else" || s.get(n) == Some(&'.') || s.get(n) == Some(&'?') {
                        i = n;
                        continue;
                    }
                    return if s.get(n) == Some(&';') { n + 1 } else { i + 1 };
                }
            }
            ';' | ',' if depth == 0 && !inner => return i + 1,
            _ => {}
        }
        i += 1;
    }
    s.len()
}

/// The paths a call past the door is written with, from the door's config:
/// `fs::read`, `File::open`, `libc::remove` (a function's path by its last
/// two segments), `.exists(` (a filesystem question of `Path`'s, which is
/// asked as a method), and a barred type's name (`OpenOptions`, `Mmap`).
/// What the deleted text test of db.rs barred is a subset of it, which
/// `code_the_door_does_not_compile_is_held_by_its_text` holds.
fn door_texts(conf: &str) -> Vec<String> {
    let mut out = BTreeSet::new();
    for p in door_table(conf, "disallowed-methods") {
        let segs: Vec<&str> = p.split("::").collect();
        let n = segs.len();
        out.insert(format!("{}::{}", segs[n - 2], segs[n - 1]));
        if segs[n - 2] == "Path" {
            out.insert(format!(".{}(", segs[n - 1]));
        }
    }
    for p in door_table(conf, "disallowed-types") {
        out.insert(p.rsplit("::").next().unwrap_or("").to_string());
    }
    out.into_iter().collect()
}

/// Where `text` stands in `s[from..to]` as a whole path (no word
/// character before a word start or after a word end).
fn text_hits(s: &[char], from: usize, to: usize, text: &str) -> Vec<usize> {
    let t: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = from;
    while i + t.len() <= to {
        if s[i..i + t.len()] == t[..]
            && (!is_word(t[0]) || boundary_before(s, i))
            && (!is_word(t[t.len() - 1]) || boundary_at(s, i + t.len()))
        {
            out.push(i);
        }
        i += 1;
    }
    out
}

/// The `use` declarations (and `extern crate`s) in `s[from..to]` that would
/// take a barred call out of reach of `door_texts`, which reads a path by
/// its last two segments: one that renames (`use std::fs as f`, then
/// `f::remove_file`), one that globs (`use std::fs::*`, then a bare
/// `remove_file`), and one that takes out a name some barred function has
/// as its last segment (`use std::fs::remove_file`). By place and what it
/// does.
fn use_hits(s: &[char], from: usize, to: usize, texts: &[String]) -> Vec<(usize, String)> {
    let fns: BTreeSet<&str> = texts
        .iter()
        .filter_map(|t| t.split_once("::").map(|(_, f)| f))
        .filter(|f| f.chars().next().is_some_and(|c| c.is_lowercase()))
        .collect();
    let mut out = Vec::new();
    for (at, w) in words(&s[from..to]) {
        let at = from + at;
        let is_use = w == "use"
            || (w == "extern"
                && words(&s[(at + 6).min(s.len())..(at + 20).min(s.len())])
                    .first()
                    .is_some_and(|(_, n)| n == "crate"));
        if !is_use || (at > 0 && s[at - 1] == ':') {
            continue;
        }
        let end = (at..to).find(|&i| s[i] == ';').unwrap_or(to);
        let body = &s[at + w.len()..end];
        let names = words(body);
        let why = if body.contains(&'*') {
            Some("globs a module".to_string())
        } else if names.iter().any(|(_, n)| n == "as") {
            Some("renames".to_string())
        } else {
            names
                .iter()
                .find(|(_, n)| fns.contains(n.as_str()))
                .map(|(_, n)| format!("takes out `{n}`"))
        };
        if let Some(why) = why {
            out.push((at, why));
        }
    }
    out
}

/// The door's config as the tree holds it.
fn door_conf() -> String {
    std::fs::read_to_string(root().join("scripts/door/clippy.toml"))
        .expect("scripts/door/clippy.toml reads")
}

/// What the door cannot compile, in one file: every `cfg` attribute whose
/// predicate does not hold in the door's build, by the scope it governs (as
/// an allow's is keyed) and the lines it governs, with each barred path written inside what it
/// governs, by line; and what fails outright -- a predicate naming
/// `clippy`, which the door's build alone sets, and a `cfg_attr` that
/// applies a `cfg`. Test code aside, and a door module's code (which may
/// call anything) aside but for the `clippy` rule.
/// The fourth part: the out-of-line modules (`mod name;`) such an
/// attribute governs, whose whole file the door's build does not compile.
type CompiledOut = (
    Vec<(String, usize, usize)>,
    Vec<(usize, String)>,
    Vec<String>,
    Vec<String>,
);

fn compiled_out(lines: &[lex::Line], door: bool, texts: &[String]) -> CompiledOut {
    let (code, line_of) = joined(lines, false);
    let (flat, _) = joined(lines, true);
    assert_eq!(
        code.len(),
        flat.len(),
        "the lexer's code and flat text line up"
    );
    let (mut regions_out, mut hits, mut errs, mut mods) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for c in cfg_preds(&flat, &code) {
        let ln = line_of[c.at];
        let names_clippy = words(&c.pred_flat.chars().collect::<Vec<_>>())
            .iter()
            .any(|(_, w)| w == "clippy");
        if names_clippy {
            errs.push(format!(
                "{}: a cfg predicate names `clippy`, which only the door's run sets: code it compiles out is code the door never sees",
                ln + 1
            ));
            continue;
        }
        if c.applies_cfg {
            errs.push(format!(
                "{}: a cfg_attr that applies a cfg: write the cfg itself, whose predicate the door reads",
                ln + 1
            ));
            continue;
        }
        let Some(inner) = c.attr else { continue };
        if door || lines[ln].test || cfg_eval(&c.pred) == Some(true) {
            continue;
        }
        // Test-only code (`cfg(all(test, ..))`) the lexer marks as test.
        let end = attr_target_end(&flat, c.end, inner);
        let scope = if inner {
            lines[ln].scope.clone()
        } else {
            let at = (c.end..flat.len())
                .find(|&i| flat[i] == '{' || flat[i] == ';')
                .unwrap_or(flat.len() - 1);
            lines[line_of[at]].scope.clone()
        };
        let scope = match scope.as_str() {
            "" | "<item>" => "<file>".to_string(),
            s => s.to_string(),
        };
        regions_out.push((scope, ln + 1, line_of[end.saturating_sub(1).max(c.end)] + 1));
        let body: String = flat[c.end..end].iter().collect();
        let ws: Vec<String> = body
            .split(|c: char| !is_word(c))
            .filter(|w| !w.is_empty())
            .map(str::to_string)
            .collect();
        let vis = ws
            .iter()
            .take_while(|w| *w == "pub" || *w == "crate" || *w == "super" || *w == "self")
            .count();
        if ws.get(vis).map(String::as_str) == Some("mod")
            && ws.len() == vis + 2
            && body.trim_end().ends_with(';')
        {
            mods.push(ws[vis + 1].clone());
        }
        for t in texts {
            for i in text_hits(&flat, c.end, end, t) {
                if !lines[line_of[i]].test {
                    hits.push((line_of[i] + 1, t.clone()));
                }
            }
        }
        for (i, why) in use_hits(&flat, c.end, end, texts) {
            if !lines[line_of[i]].test {
                hits.push((line_of[i] + 1, format!("a use that {why}")));
            }
        }
    }
    hits.sort();
    hits.dedup();
    (regions_out, hits, errs, mods)
}

/// The file of module `name` declared out of line in `parent`.
fn child_file(src: &BTreeMap<String, String>, parent: &str, name: &str) -> Option<String> {
    let dir = match parent
        .strip_suffix("/mod.rs")
        .or_else(|| parent.strip_suffix("/lib.rs"))
    {
        Some(d) => d.to_string(),
        None => parent.trim_end_matches(".rs").to_string(),
    };
    [format!("{dir}/{name}.rs"), format!("{dir}/{name}/mod.rs")]
        .into_iter()
        .find(|f| src.contains_key(f))
}

/// The files the door's build compiles none of: each brought in by an
/// out-of-line module under a `cfg` that does not hold there, and every
/// module such a file declares.
fn files_compiled_out(src: &BTreeMap<String, String>, texts: &[String]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut todo: Vec<String> = Vec::new();
    for (f, text) in src.iter().filter(|(f, _)| f.ends_with(".rs")) {
        let (_, _, _, mods) = compiled_out(&regions(text), false, texts);
        todo.extend(mods.iter().filter_map(|m| child_file(src, f, m)));
    }
    while let Some(f) = todo.pop() {
        if out.insert(f.clone()) {
            let lines = regions(&src[&f]);
            let (s, line_of) = joined(&lines, true);
            for (at, w) in words(&s) {
                if w != "mod" || lines[line_of[at]].test {
                    continue;
                }
                let k = skip_ws(&s, at + 3);
                if let Some((0, n)) = words(&s[k..(k + 80).min(s.len())]).first().cloned() {
                    if s.get(skip_ws(&s, k + n.len())) == Some(&';') {
                        todo.extend(child_file(src, &f, &n));
                    }
                }
            }
        }
    }
    out
}

/// The out-of-line modules (`mod name;`) and `include!`s of a door
/// module's code: a file they bring in takes the module's allow with it and
/// is a door module the list does not name.
fn door_children(lines: &[lex::Line]) -> Vec<usize> {
    let (s, line_of) = joined(lines, true);
    let mut out = Vec::new();
    for (at, w) in words(&s) {
        if lines[line_of[at]].test || (at > 0 && s[at - 1] == ':') {
            continue;
        }
        let k = skip_ws(&s, at + w.len());
        let hit = match w.as_str() {
            "mod" => words(&s[k..(k + 80).min(s.len())])
                .first()
                .is_some_and(|(o, n)| *o == 0 && s.get(skip_ws(&s, k + n.len())) == Some(&';')),
            "include" => s.get(k) == Some(&'!'),
            _ => false,
        };
        if hit {
            out.push(line_of[at] + 1);
        }
    }
    out
}

/// What the door's source rules measure, by (kind, file, scope), with the
/// lines of each; and what fails outright.
type DoorMeasured = (BTreeMap<DoorKey, usize>, BTreeMap<DoorKey, Vec<usize>>);

fn door_measure(src: &BTreeMap<String, String>) -> Result<DoorMeasured, String> {
    let mut counts: BTreeMap<DoorKey, usize> = BTreeMap::new();
    let mut at: BTreeMap<DoorKey, Vec<usize>> = BTreeMap::new();
    let mut errs = Vec::new();
    let mut put = |k: DoorKey, n: usize, ln: usize| {
        *counts.entry(k.clone()).or_insert(0) += n;
        at.entry(k).or_default().push(ln);
    };
    let texts = door_texts(&door_conf());
    let whole_out = files_compiled_out(src, &texts);
    for (f, text) in src.iter().filter(|(f, _)| f.ends_with(".rs")) {
        let lines = regions(text);
        for (scope, ln) in door_allows(text) {
            put(("allow".into(), f.clone(), scope), 1, ln);
        }
        let door = DOOR_MODS.contains(&f.as_str());
        let (outs, mut hits, cerrs, _) = compiled_out(&lines, door, &texts);
        if whole_out.contains(f) && !door {
            let (s, line_of) = joined(&lines, true);
            for t in &texts {
                for i in text_hits(&s, 0, s.len(), t) {
                    if !lines[line_of[i]].test {
                        hits.push((line_of[i] + 1, t.clone()));
                    }
                }
            }
            for (i, why) in use_hits(&s, 0, s.len(), &texts) {
                if !lines[line_of[i]].test {
                    hits.push((line_of[i] + 1, format!("a use that {why}")));
                }
            }
        }
        for (scope, ln, last) in outs {
            if std::env::var_os("SUPDB_DOOR_PRINT").is_some() {
                println!("# cfgout {f}:{ln}-{last}");
            }
            put(("cfgout".into(), f.clone(), scope), 1, ln);
        }
        for (ln, t) in hits {
            errs.push(format!(
                "{f}:{ln}: `{t}` in code the door's build compiles out, which its lint never sees: go through the door"
            ));
        }
        for e in cerrs {
            errs.push(format!("{f}:{e}"));
        }
        if door {
            for ln in door_children(&lines) {
                errs.push(format!(
                    "{f}:{ln}: a module or an include brought into a door module's file takes its allow with it: a door module is one file of DOOR_MODS"
                ));
            }
        }
        for (i, l) in lines.iter().enumerate() {
            if l.test {
                continue;
            }
            let n = thread_paths(&l.flat);
            if n > 0 {
                put(("thread".into(), f.clone(), "*".into()), n, i + 1);
            }
            let n = proc_literals(&l.code);
            if n > 0 && !door {
                put(("literal".into(), f.clone(), l.scope.clone()), n, i + 1);
            }
            let c: Vec<char> = l.flat.chars().collect();
            if !door
                && words(&c)
                    .iter()
                    .any(|(at, w)| w == "concat" && c.get(skip_ws(&c, at + w.len())) == Some(&'!'))
            {
                errs.push(format!(
                    "{f}:{}: a string put together by concat! is a literal the /proc rule cannot read: write it whole",
                    i + 1
                ));
            }
        }
        for (ln, why) in thread_uses(&lines) {
            errs.push(format!(
                "{f}:{ln}: a use the thread count cannot follow, it {why}; call it as thread::name, which the count sees"
            ));
        }
        if f != "src/wasmapi.rs" {
            for ln in foreign_blocks(&lines) {
                errs.push(format!(
                    "{f}:{ln}: a foreign block outside src/wasmapi.rs declares what the door's lint names in libc"
                ));
            }
        }
        if f == "src/ordindex.rs" {
            let open: String = lines
                .iter()
                .filter(|l| !l.test && l.scope == "OrdIndex::open_bound")
                .map(|l| l.code.as_str())
                .collect();
            if !open.contains("vault::map(") {
                errs.push(
                    "src/ordindex.rs: OrdIndex::open_bound does not map through vault::map".into(),
                );
            }
        }
    }
    if errs.is_empty() {
        Ok((counts, at))
    } else {
        Err(errs.join("\n"))
    }
}

/// `tests/data/door.txt`: kind, file, scope, count, reason.
fn door_parse(text: &str) -> Result<BTreeMap<DoorKey, usize>, String> {
    let mut out = BTreeMap::new();
    for (i, l) in text.lines().enumerate() {
        if l.starts_with('#') || l.trim().is_empty() {
            continue;
        }
        let c: Vec<&str> = l.split('\t').collect();
        let bad = |why: &str| format!("tests/data/door.txt line {}: {why}: {l}", i + 1);
        if c.len() < 5 || c[4].trim().is_empty() {
            return Err(bad("five columns, the last a reason"));
        }
        if !DOOR_KINDS.contains(&c[0]) {
            return Err(bad("a kind that is not allow, literal, thread or cfgout"));
        }
        let n: usize = c[3]
            .parse()
            .map_err(|_| bad("a count that is not a number"))?;
        if n == 0 {
            return Err(bad("a count of zero"));
        }
        if out
            .insert((c[0].into(), c[1].into(), c[2].into()), n)
            .is_some()
        {
            return Err(bad("a key listed twice"));
        }
    }
    Ok(out)
}

/// The door's verdict over `src` against the listed table.
fn door_check(src: &BTreeMap<String, String>, listed: &str) -> Result<(), String> {
    let want = door_parse(listed)?;
    let (have, at) = door_measure(src)?;
    if std::env::var_os("SUPDB_DOOR_PRINT").is_some() {
        for ((kind, file, scope), n) in &have {
            println!("{kind}\t{file}\t{scope}\t{n}\t?");
        }
    }
    let keys: BTreeSet<&DoorKey> = have.keys().chain(want.keys()).collect();
    let mut errs = Vec::new();
    for k in keys {
        let (h, w) = (
            have.get(k).copied().unwrap_or(0),
            want.get(k).copied().unwrap_or(0),
        );
        if h == w {
            continue;
        }
        let (kind, file, scope) = k;
        let lines = at
            .get(k)
            .map(|v| {
                v.iter()
                    .map(|l| l.to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        let lines = if lines.is_empty() {
            String::new()
        } else {
            format!(" (lines {lines})")
        };
        errs.push(if h > w {
            format!("{kind} {file} {scope}: {h} > {w} listed: the door grew{lines}")
        } else {
            format!("{kind} {file} {scope}: {h} < {w} listed: lower tests/data/door.txt{lines}")
        });
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(errs.join("\n"))
    }
}

fn door_listed(root: &Path) -> String {
    std::fs::read_to_string(root.join("tests/data/door.txt")).expect("tests/data/door.txt reads")
}

#[test]
fn the_door_holds_what_clippy_cannot() {
    let root = root();
    if let Err(e) = door_check(&sources(&root), &door_listed(&root)) {
        panic!("the door, where clippy cannot hold it:\n{e}");
    }
}

/// The real tree with `line` put first in fn `name` of `file`, with the
/// listed table, for a red input.
fn door_edited(file: &str, name: &str, line: &str) -> (BTreeMap<String, String>, String) {
    (
        edited(file, |t| first_statement(t, name, line)),
        door_listed(&root()),
    )
}

#[test]
fn a_new_allow_of_the_door_fails_in_each_spelling() {
    let anchor = "drop_written";
    for attr in [
        "#[allow(clippy::disallowed_methods)]",
        "#[allow(clippy::disallowed_types)]",
        "#[expect(clippy::disallowed_methods)]",
        "#[allow(clippy::style)]",
        "#[allow(clippy::all)]",
        "#[allow(warnings)]",
        "#[allow(dead_code, clippy :: disallowed_methods)]",
        "#[cfg_attr(target_os = \"linux\", allow(clippy::disallowed_methods))]",
    ] {
        let (src, listed) = door_edited(
            "src/db/zfile.rs",
            anchor,
            &format!("{attr}\n    let _ = std::fs::read(\"/\");"),
        );
        let e = door_check(&src, &listed).expect_err(attr);
        assert!(
            e.contains("allow src/db/zfile.rs drop_written: 1 > 0 listed"),
            "{attr}: {e}"
        );
    }
    // An allow a macro writes from its input: the attribute names a
    // metavariable, which may expand to the door's lints.
    for mac in [
        "macro_rules! quiet { ($l:ident, $($i:item)*) => { $(#[allow(clippy::$l)] $i)* } }\nquiet!(disallowed_methods, fn door_probe() { let _ = std::fs::read(\"/\"); });\n",
        "macro_rules! quiet { ($l:path, $($i:item)*) => { $(#[allow($l)] $i)* } }\nquiet!(clippy::disallowed_methods, fn door_probe() { let _ = std::fs::read(\"/\"); });\n",
        // The whole attribute a metavariable, the allow handed over as tokens.
        "macro_rules! quiet { ($a:meta; $e:expr) => { #[$a] let _ = $e; } }\nfn door_probe() { quiet!(allow(clippy::disallowed_methods); std::fs::remove_file(\"/\")); }\n",
        // Each half alone: the attribute a metavariable, and the allow
        // handed to a macro written elsewhere.
        "macro_rules! quiet { ($a:meta) => { #[$a] fn door_probe() { let _ = std::fs::read(\"/\"); } } }\n",
        "fn door_probe() { quiet!(allow(clippy::disallowed_methods); std::fs::remove_file(\"/\")); }\n",
    ] {
        let src = edited("src/db/zfile.rs", |t| format!("{t}\n{mac}"));
        let e = door_check(&src, &door_listed(&root())).expect_err(mac);
        assert!(
            e.contains("allow src/db/zfile.rs ") && e.contains("the door grew"),
            "{mac}: {e}"
        );
    }
    // On an item, the allow is the item's.
    let src = edited("src/db/zfile.rs", |t| {
        t.replacen(
            "fn drop_written(",
            "#[allow(clippy::disallowed_methods)]\nfn drop_written(",
            1,
        )
    });
    let e = door_check(&src, &door_listed(&root())).expect_err("an item's allow");
    assert!(
        e.contains("allow src/db/zfile.rs drop_written: 1 > 0"),
        "{e}"
    );
    // A module's own, at the top of a file.
    let src = edited("src/db/zselect.rs", |t| {
        format!("#![allow(clippy::disallowed_methods)]\n{t}")
    });
    let e = door_check(&src, &door_listed(&root())).expect_err("a module's allow");
    assert!(e.contains("allow src/db/zselect.rs <file>: 1 > 0"), "{e}");
    // Not the door's lints, or not an allow, or a comment: nothing.
    for line in [
        "#[allow(clippy::needless_return)]\n    let _ = 0;",
        "#[deny(clippy::disallowed_methods)]\n    let _ = 0;",
        "// #[allow(clippy::disallowed_methods)]",
        "let _ = \"#[allow(clippy::disallowed_methods)]\";",
    ] {
        let (src, listed) = door_edited("src/db/zfile.rs", anchor, line);
        door_check(&src, &listed).unwrap_or_else(|e| panic!("{line}: {e}"));
    }
}

#[test]
fn an_allow_moved_or_taken_away_fails_until_the_list_follows() {
    let listed = door_listed(&root());
    // `major_faults_of`'s allow moved onto `drop_written`.
    let src = edited("src/db/zfile.rs", |t| {
        let t = t.replacen(
            "fn drop_written(",
            "#[allow(clippy::disallowed_methods)]\nfn drop_written(",
            1,
        );
        let at = t.find("\nfn major_faults_of(").expect("major_faults_of");
        let allow = t[..at].rfind("#[allow(").expect("major_faults_of's allow");
        let end = allow + t[allow..].find('\n').unwrap() + 1;
        format!("{}{}", &t[..allow], &t[end..])
    });
    let e = door_check(&src, &listed).expect_err("a move");
    assert!(e.contains("drop_written: 1 > 0"), "{e}");
    assert!(e.contains("major_faults_of: 0 < 1 listed: lower"), "{e}");
}

#[test]
fn a_proc_path_outside_the_door_fails_and_a_tests_does_not() {
    let (src, listed) = door_edited(
        "src/db/zfile.rs",
        "drop_written",
        "let _ = \"/proc/self/status\";",
    );
    let e = door_check(&src, &listed).expect_err("a /proc literal");
    assert!(
        e.contains("literal src/db/zfile.rs drop_written: 1 > 0"),
        "{e}"
    );
    let (src, listed) = door_edited("src/db/zfile.rs", "drop_written", "let _ = \"/sys\";");
    door_check(&src, &listed).expect_err("a /sys literal");
    // A path put together from pieces the rule cannot read.
    let (src, listed) = door_edited(
        "src/db/zfile.rs",
        "drop_written",
        "let _ = concat!(\"/pro\", \"c/self/status\");",
    );
    let e = door_check(&src, &listed).expect_err("a concat! literal");
    assert!(e.contains("put together by concat!"), "{e}");
    // Test code reads what it likes; the door's modules are the door.
    let src = edited("src/db/zfile.rs", |t| {
        format!("{t}\n#[cfg(test)]\nmod door_probe {{\n    fn p() {{ let _ = \"/proc/self/stat\"; }}\n}}\n")
    });
    door_check(&src, &door_listed(&root())).expect("a test's /proc literal");
    let (src, listed) = door_edited("src/db/vault.rs", "sync_dir", "let _ = \"/proc/x\";");
    door_check(&src, &listed).expect("a /proc literal in the door");
    // Not a path's start.
    let (src, listed) = door_edited(
        "src/db/zfile.rs",
        "drop_written",
        "let _ = (\"/process\", \"/system\", \"x/proc/\");",
    );
    door_check(&src, &listed).expect("not /proc or /sys");
}

#[test]
fn a_thread_call_added_fails_and_a_use_of_a_thread_fn_fails() {
    let (src, listed) = door_edited(
        "src/db/zfile.rs",
        "drop_written",
        "std::thread::yield_now();",
    );
    let e = door_check(&src, &listed).expect_err("a thread:: path");
    assert!(e.contains("thread src/db/zfile.rs *:"), "{e}");
    assert!(e.contains("the door grew"), "{e}");
    for u in [
        "use std::thread::spawn;",
        "use std::thread::{park, JoinHandle};",
        "use std::{thread::sleep as nap};",
    ] {
        let src = edited("src/db/zfile.rs", |t| format!("{u}\n{t}"));
        let e = door_check(&src, &door_listed(&root())).expect_err(u);
        assert!(
            e.contains("takes a function out of std::thread"),
            "{u}: {e}"
        );
    }
    // A rename, a glob or a type that spawns: a call through any of them
    // holds no `thread::` path.
    for (u, why) in [
        ("use std::thread as t;", "renames std::thread"),
        ("use std::{io, thread as t};", "renames std::thread"),
        ("use std::thread::{self as t};", "renames std::thread"),
        ("use std::thread::*;", "globs std::thread"),
        (
            "use std::thread::Builder;",
            "takes Builder out of std::thread",
        ),
        (
            "use std::thread::{JoinHandle, Scope};",
            "takes Scope out of std::thread",
        ),
    ] {
        let src = edited("src/db/zfile.rs", |t| format!("{u}\n{t}"));
        let e = door_check(&src, &door_listed(&root())).expect_err(u);
        assert!(
            e.contains("the thread count cannot follow") && e.contains(why),
            "{u}: {e}"
        );
    }
    // A door module re-exporting the module under another name is a rename
    // too, though the door's own thread calls are not counted.
    let src = edited("src/db/pager.rs", |t| {
        format!("{t}\npub(crate) use std::thread as pth;\n")
    });
    let e = door_check(&src, &door_listed(&root())).expect_err("a re-export");
    assert!(
        e.contains("src/db/pager.rs:") && e.contains("renames std::thread"),
        "{e}"
    );
    for u in [
        "use std::thread;",
        "use std::thread::JoinHandle;",
        "use std::thread::{self, JoinHandle};",
        "use std::thread::{self, JoinHandle as Handle, ThreadId};",
        "use std::io::{self, Read};",
    ] {
        let src = edited("src/db/zfile.rs", |t| format!("{u}\n{t}"));
        let e = door_check(&src, &door_listed(&root()));
        assert!(
            !e.is_err_and(|e| e.contains("takes a function")),
            "{u} takes no function"
        );
    }
}

#[test]
fn a_foreign_block_outside_wasmapi_fails() {
    for b in [
        "extern \"C\" {\n    fn madvise(a: *mut u8, n: usize, adv: i32) -> i32;\n}\n",
        "extern {\n    fn open(p: *const u8, f: i32) -> i32;\n}\n",
        "unsafe extern \"C\" {\n    fn sync();\n}\n",
        // Written by a macro: the ABI a metavariable, or the keyword itself
        // handed over.
        "macro_rules! ffi { ($a:literal) => { extern $a { fn unlink(p: *const std::ffi::c_char) -> i32; } } }\nffi!(\"C\");\n",
        "macro_rules! ffi { ($k:tt) => { $k \"C\" { fn unlink(p: *const std::ffi::c_char) -> i32; } } }\nffi!(extern);\n",
    ] {
        let src = edited("src/db/zfile.rs", |t| format!("{t}\n{b}"));
        let e = door_check(&src, &door_listed(&root())).expect_err(b);
        assert!(e.contains("a foreign block outside src/wasmapi.rs"), "{e}");
    }
    // A function of the C ABI, or a pointer to one, declares nothing.
    let src = edited("src/db/zfile.rs", |t| {
        format!("{t}\npub extern \"C\" fn door_probe() {{}}\ntype DoorProbe = unsafe extern \"C\" fn() -> u8;\n")
    });
    door_check(&src, &door_listed(&root())).expect("no foreign block");
}

#[test]
fn the_ordered_index_opens_through_the_door() {
    let src = edited("src/ordindex.rs", |t| {
        t.replacen(
            "crate::db::vault::map(path)?",
            "crate::bytes::MmapBytes::open(path)?",
            2,
        )
    });
    let e = door_check(&src, &door_listed(&root())).expect_err("a map past the door");
    assert!(
        e.contains("OrdIndex::open_bound does not map through vault::map"),
        "{e}"
    );
}

#[test]
fn the_door_table_is_read_as_it_says() {
    for (bad, why) in [
        ("allow\tsrc/x.rs\tf\t1\n", "five columns"),
        ("allow\tsrc/x.rs\tf\t1\t \n", "five columns"),
        ("deny\tsrc/x.rs\tf\t1\tr\n", "a kind"),
        ("allow\tsrc/x.rs\tf\tone\tr\n", "not a number"),
        ("allow\tsrc/x.rs\tf\t0\tr\n", "a count of zero"),
        (
            "allow\tsrc/x.rs\tf\t1\tr\nallow\tsrc/x.rs\tf\t2\tr\n",
            "listed twice",
        ),
    ] {
        let e = door_parse(bad).expect_err(bad);
        assert!(e.contains(why), "{bad}: {e}");
    }
    assert_eq!(door_parse("# a comment\n\n").unwrap().len(), 0);
}

/// The paths of one table of `scripts/door/clippy.toml` (`disallowed-methods`
/// or `disallowed-types`): every quoted string in it that is a path, which a
/// reason is not.
fn door_table(conf: &str, table: &str) -> Vec<String> {
    let head = format!("\n{table} = [");
    let Some(at) = conf.find(&head) else {
        return Vec::new();
    };
    let body = &conf[at + head.len()..];
    let body = &body[..body.find("\n]").unwrap_or(body.len())];
    let body: String = body
        .lines()
        .map(|l| l.split('#').next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n");
    body.split('"')
        .skip(1)
        .step_by(2)
        .filter(|s| s.contains("::") && !s.contains(' '))
        .map(str::to_string)
        .collect()
}

/// What is wrong with the door's config: a table missing or empty, or an
/// entry whose last segment is not of its table's kind. An entry of the
/// wrong kind may resolve to something no call can name -- a tuple
/// struct's constructor, for a type written into the methods' table --
/// which clippy accepts without a word and bars nothing by.
fn door_conf_check(conf: &str) -> Result<(), String> {
    let mut errs = Vec::new();
    for (table, wants_fn) in [("disallowed-methods", true), ("disallowed-types", false)] {
        let paths = door_table(conf, table);
        if paths.is_empty() {
            errs.push(format!("{table}: no entries"));
        }
        for p in paths {
            let last = p.rsplit("::").next().unwrap_or("");
            let is_fn = last.chars().next().is_some_and(|c| c.is_lowercase());
            if is_fn != wants_fn {
                errs.push(format!(
                    "{table}: `{p}` is a {} path",
                    if is_fn { "function's" } else { "type's" }
                ));
            }
        }
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(errs.join("\n"))
    }
}

#[test]
fn each_table_of_the_doors_config_names_its_kind() {
    let conf = std::fs::read_to_string(root().join("scripts/door/clippy.toml"))
        .expect("scripts/door/clippy.toml reads");
    door_conf_check(&conf).unwrap_or_else(|e| panic!("scripts/door/clippy.toml:\n{e}"));
    assert!(door_table(&conf, "disallowed-methods").len() > 50);
    assert!(door_table(&conf, "disallowed-types").contains(&"std::fs::OpenOptions".to_string()));
    // A type moved into the methods' table, and a function into the types'.
    let moved = conf.replacen(
        "disallowed-methods = [\n",
        "disallowed-methods = [\n  \"std::fs::OpenOptions\",\n",
        1,
    );
    let e = door_conf_check(&moved).expect_err("a type among the methods");
    assert!(
        e.contains("disallowed-methods: `std::fs::OpenOptions` is a type's"),
        "{e}"
    );
    let moved = conf.replacen(
        "disallowed-types = [\n",
        "disallowed-types = [\n  { path = \"std::fs::read\", reason = \"a b\" },\n",
        1,
    );
    let e = door_conf_check(&moved).expect_err("a function among the types");
    assert!(
        e.contains("disallowed-types: `std::fs::read` is a function's"),
        "{e}"
    );
    let e = door_conf_check("").expect_err("no tables");
    assert!(e.contains("disallowed-methods: no entries"), "{e}");
}

/// The files of the resolved libc that declare its functions for the
/// door's builds, glibc on x86_64 and on aarch64 (the two Linux legs of CI),
/// relative to the crate's directory; and the directories whose every file
/// is one.
const LIBC_FILES: &[&str] = &[
    "src/unix/mod.rs",
    "src/unix/linux_like/mod.rs",
    "src/unix/linux_like/linux_l4re_shared.rs",
    "src/unix/linux_like/linux/mod.rs",
    "src/unix/linux_like/linux/arch/mod.rs",
    "src/unix/linux_like/linux/arch/generic/mod.rs",
    "src/unix/linux_like/linux/gnu/mod.rs",
    "src/unix/linux_like/linux/gnu/b64/mod.rs",
    "src/unix/linux_like/linux/gnu/b64/x86_64/mod.rs",
    "src/unix/linux_like/linux/gnu/b64/x86_64/not_x32.rs",
    "src/unix/linux_like/linux/gnu/b64/aarch64/mod.rs",
    "src/unix/linux_like/linux/gnu/b64/aarch64/lp64.rs",
];
const LIBC_DIRS: &[&str] = &["src/new/common", "src/new/glibc", "src/new/linux_uapi"];

/// The source of the libc `Cargo.lock` resolves, from cargo's registry.
fn libc_source() -> PathBuf {
    let lock = std::fs::read_to_string(root().join("Cargo.lock")).expect("Cargo.lock reads");
    let at = lock
        .find("name = \"libc\"\nversion = \"")
        .expect("libc in Cargo.lock");
    let rest = &lock[at + "name = \"libc\"\nversion = \"".len()..];
    let version = &rest[..rest.find('"').expect("a version")];
    let home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").expect("HOME")).join(".cargo"));
    let reg = home.join("registry/src");
    let found = std::fs::read_dir(&reg)
        .unwrap_or_else(|e| {
            panic!(
                "{}: {e}: the libc source the door is held to",
                reg.display()
            )
        })
        .filter_map(|e| e.ok())
        .map(|e| e.path().join(format!("libc-{version}")))
        .find(|p| p.is_dir());
    found.unwrap_or_else(|| panic!("libc-{version} is not under {}", reg.display()))
}

/// Every function the files of `LIBC_FILES` and `LIBC_DIRS` under `dir`
/// declare with a string argument, a `*const c_char` or a `*mut c_char`:
/// the arguments a path is passed in, whatever they are called (`unlink`'s
/// is `c`). By name, with the file that declares it.
fn libc_string_calls(dir: &Path) -> BTreeMap<String, String> {
    let mut files: Vec<String> = LIBC_FILES.iter().map(|f| f.to_string()).collect();
    for d in LIBC_DIRS {
        let mut todo = vec![dir.join(d)];
        while let Some(p) = todo.pop() {
            for e in std::fs::read_dir(&p).into_iter().flatten().flatten() {
                let q = e.path();
                if q.is_dir() {
                    todo.push(q);
                } else if q.extension().is_some_and(|x| x == "rs") {
                    files.push(q.strip_prefix(dir).unwrap().to_string_lossy().into_owned());
                }
            }
        }
    }
    let mut out = BTreeMap::new();
    for f in files {
        let text = std::fs::read_to_string(dir.join(&f))
            .unwrap_or_else(|e| panic!("libc's {f}: {e}: its layout moved, read LIBC_FILES again"));
        let text: String = text
            .lines()
            .map(|l| l.split("//").next().unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n");
        let s: Vec<char> = text.chars().collect();
        for (at, w) in words(&s) {
            if w != "fn" || !s[..at].ends_with(&['p', 'u', 'b', ' ']) {
                continue;
            }
            let Some((o, name)) = words(&s[at + 2..(at + 80).min(s.len())]).first().cloned() else {
                continue;
            };
            let open = skip_ws(&s, at + 2 + o + name.len());
            if s.get(open) != Some(&'(') {
                continue;
            }
            // The argument list, split at its top-level commas.
            let (mut depth, mut args, mut cur) = (0i32, Vec::new(), String::new());
            for k in open + 1..s.len() {
                let c = s[k];
                match c {
                    '(' | '<' => depth += 1,
                    ')' if depth == 0 => break,
                    ')' => depth -= 1,
                    '>' if s[k - 1] != '-' => depth -= 1,
                    ',' if depth == 0 => {
                        args.push(std::mem::take(&mut cur));
                        continue;
                    }
                    _ => {}
                }
                cur.push(c);
            }
            args.push(cur);
            let names_path = args.iter().any(|a| {
                let Some((_, ty)) = a.split_once(':') else {
                    return false;
                };
                let ty: String = ty.chars().filter(|c| !c.is_whitespace()).collect();
                let ty = ty
                    .strip_prefix("*const")
                    .or_else(|| ty.strip_prefix("*mut"))
                    .unwrap_or("");
                ty.rsplit("::").next() == Some("c_char") && !ty.starts_with('*')
            });
            if names_path {
                out.entry(name).or_insert_with(|| f.clone());
            }
        }
    }
    out
}

/// `tests/data/door-libc.txt`: the libc functions with a string argument
/// that act on no file, each with its reason.
fn door_libc_notfile(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| {
            let (n, why) = l.split_once('\t').unwrap_or((l, ""));
            assert!(
                !why.trim().is_empty(),
                "tests/data/door-libc.txt: {l}: a reason"
            );
            (n.to_string(), why.to_string())
        })
        .collect()
}

/// What of `calls` the config does not bar and the list does not excuse,
/// and what of the list names no call or a call the config bars.
fn libc_unclassed(
    calls: &BTreeMap<String, String>,
    barred: &BTreeSet<String>,
    notfile: &BTreeMap<String, String>,
) -> Result<(), String> {
    let mut errs = Vec::new();
    for (n, f) in calls {
        if !barred.contains(n) && !notfile.contains_key(n) {
            errs.push(format!(
                "libc::{n} ({f}) takes a string, which may be a path: bar it in scripts/door/clippy.toml, or say in tests/data/door-libc.txt why it acts on no file"
            ));
        }
    }
    for n in notfile.keys() {
        if !calls.contains_key(n) {
            errs.push(format!(
                "tests/data/door-libc.txt: {n} is no libc call with a string"
            ));
        } else if barred.contains(n) {
            errs.push(format!("tests/data/door-libc.txt: {n} is barred as well"));
        }
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(errs.join("\n"))
    }
}

#[test]
fn every_libc_call_that_takes_a_string_is_barred_or_said_to_touch_no_file() {
    let calls = libc_string_calls(&libc_source());
    for n in [
        "open",
        "unlink",
        "mkstemp",
        "execveat",
        "setmntent",
        "utime",
        "posix_spawn_file_actions_addopen",
        "strlen",
    ] {
        assert!(calls.contains_key(n), "the scan finds libc::{n}: {calls:?}");
    }
    assert!(calls.len() > 200, "{}", calls.len());
    let barred: BTreeSet<String> = door_table(&door_conf(), "disallowed-methods")
        .iter()
        .filter_map(|p| p.strip_prefix("libc::").map(str::to_string))
        .collect();
    let notfile = door_libc_notfile(
        &std::fs::read_to_string(root().join("tests/data/door-libc.txt"))
            .expect("tests/data/door-libc.txt reads"),
    );
    libc_unclassed(&calls, &barred, &notfile).unwrap_or_else(|e| panic!("{e}"));
    // An entry taken out of the config, a call the list names wrongly.
    let mut less = barred.clone();
    less.remove("utime");
    let e = libc_unclassed(&calls, &less, &notfile).expect_err("utime unbarred");
    assert!(
        e.contains("libc::utime (src/unix/mod.rs) takes a string"),
        "{e}"
    );
    let mut wrong = notfile.clone();
    wrong.insert("open".into(), "r".into());
    wrong.insert("no_such_fn".into(), "r".into());
    let e = libc_unclassed(&calls, &barred, &wrong).expect_err("a list of wrong names");
    assert!(
        e.contains("open is barred as well") && e.contains("no_such_fn is no libc call"),
        "{e}"
    );
}

#[test]
fn a_cfg_predicate_is_read_as_the_doors_build_reads_it() {
    for (p, want) in [
        ("debug_assertions", Some(true)),
        ("not(debug_assertions)", Some(false)),
        ("target_os = \"linux\"", Some(true)),
        ("not(target_os = \"linux\")", Some(false)),
        (
            "all(target_os = \"linux\", not(supdb_emulated))",
            Some(true),
        ),
        (
            "not(all(target_os = \"linux\", target_env = \"gnu\"))",
            Some(false),
        ),
        (
            "any(target_arch = \"x86_64\", target_arch = \"aarch64\")",
            Some(true),
        ),
        ("target_arch = \"aarch64\"", Some(false)),
        ("not(target_family = \"wasm\")", Some(true)),
        ("windows", Some(false)),
        ("feature = \"x\"", None),
        ("not(somebodys_cfg)", None),
        ("any(windows, somebodys_cfg)", None),
        ("all(windows, somebodys_cfg)", Some(false)),
        // Every name the door's build decides, each way.
        ("unix", Some(true)),
        ("test", Some(false)),
        ("doc", Some(false)),
        ("miri", Some(false)),
        ("supdb_emulated", Some(false)),
        ("supdb_tsan", Some(false)),
        ("loom", Some(false)),
        ("supdb_guided", Some(false)),
        ("all(target_arch = \"x86_64\", not(supdb_tsan))", Some(true)),
        ("target_family = \"unix\"", Some(true)),
        ("target_family = \"windows\"", Some(false)),
        ("target_env = \"gnu\"", Some(true)),
        ("target_env = \"musl\"", Some(false)),
        ("target_pointer_width = \"64\"", Some(true)),
        ("target_pointer_width = \"32\"", Some(false)),
        ("target_endian = \"little\"", Some(true)),
        ("target_endian = \"big\"", Some(false)),
        ("target_vendor = \"unknown\"", Some(true)),
        ("target_vendor = \"apple\"", Some(false)),
        ("panic = \"unwind\"", Some(true)),
        ("panic = \"abort\"", Some(false)),
        // The tests' seams, compiled in one of the door's two builds either
        // way, and in neither where a predicate asks for both.
        ("feature = \"testing\"", Some(true)),
        ("not(feature = \"testing\")", Some(true)),
        (
            "all(feature = \"testing\", not(feature = \"testing\"))",
            Some(false),
        ),
        ("all(feature = \"testing\", windows)", Some(false)),
        // The cipher, as the tests' seams: in the build of every feature.
        ("feature = \"cipher\"", Some(true)),
        ("not(feature = \"cipher\")", Some(true)),
        (
            "all(feature = \"cipher\", not(feature = \"testing\"))",
            Some(false),
        ),
    ] {
        assert_eq!(cfg_eval(p), want, "{p}");
    }
    // What an outer attribute governs ends with its item, statement, arm
    // or expression, an `else` and a method chain included.
    for (src, governed) in [
        ("fn a() {} fn b() {}", "fn a() {}"),
        (
            "let x = if c { 1 } else { 2 }; y();",
            "let x = if c { 1 } else { 2 };",
        ),
        ("{ a() } b();", "{ a() }"),
        ("A | B => f(x), _ => g(),", "A | B => f(x),"),
        ("use a::{b, c}; d();", "use a::{b, c};"),
        ("x.f() }", "x.f() "),
        ("#[inline] fn a() { b() } c", "#[inline] fn a() { b() }"),
        ("let y = S { a }.f()?; z", "let y = S { a }.f()?;"),
    ] {
        let s: Vec<char> = src.chars().collect();
        let end = attr_target_end(&s, 0, false);
        assert_eq!(s[..end].iter().collect::<String>(), governed, "{src}");
    }
    let s: Vec<char> = "fn a() {} fn b() {} } fn c() {}".chars().collect();
    assert_eq!(
        attr_target_end(&s, 0, true),
        20,
        "an inner attribute's scope"
    );
}

#[test]
fn code_the_door_does_not_compile_is_held_by_its_text() {
    // The deleted text test of db.rs barred these, and the texts the
    // config gives bar each.
    let texts = door_texts(&door_conf());
    for old in [
        "File::open",
        "File::create",
        "OpenOptions",
        "fs::rename",
        "fs::hard_link",
        "fs::remove_file",
        "fs::read_dir",
        "fs::metadata",
        "fs::read",
        "fs::write",
        "fs::copy",
        "MmapBytes::open",
        ".exists(",
        "libc::remove",
        "Command",
    ] {
        assert!(texts.iter().any(|t| t == old), "{old} among {texts:?}");
    }
    // And every entry of the config, a function by its last two segments,
    // a type by its last.
    let conf = door_conf();
    for p in door_table(&conf, "disallowed-methods") {
        let segs: Vec<&str> = p.rsplitn(3, "::").collect();
        let t = format!("{}::{}", segs[1], segs[0]);
        assert!(texts.contains(&t), "{p}: {t} among the texts");
    }
    for p in door_table(&conf, "disallowed-types") {
        let t = p.rsplit("::").next().unwrap().to_string();
        assert!(texts.contains(&t), "{p}: {t} among the texts");
    }
    assert!(
        files_compiled_out(&sources(&root()), &texts).contains("src/wasmapi.rs"),
        "the browser's ABI is a file the door's build does not compile"
    );
    // A barred path in code each kind of predicate compiles out.
    for line in [
        "#[cfg(not(debug_assertions))] let _ = std::path::Path::new(\"/x\").exists();",
        "#[cfg(not(target_os = \"linux\"))] let _ = std::fs::read(\"/x\");",
        "#[cfg(target_arch = \"aarch64\")] unsafe { libc::remove(c\"/x\".as_ptr()) };",
        "#[cfg(somebodys_cfg)] let _ = std::process::Command::new(\"rm\");",
        "#[cfg(windows)] let _ = if true { 1 } else { std::fs::write(\"/x\", b\"\").map(|_| 1).unwrap_or(0) };",
    ] {
        let (src, listed) = door_edited("src/db.rs", "seal", line);
        let e = door_check(&src, &listed).expect_err(line);
        assert!(
            e.contains("in code the door's build compiles out"),
            "{line}: {e}"
        );
    }
    // A use that renames, globs or takes a barred function out, in code
    // compiled out, where the texts would not see the call it leads to.
    for line in [
        "#[cfg(not(debug_assertions))] let _ = (1, { use std::fs as f; f::remove_file(\"/\") });",
        "#[cfg(not(target_os = \"linux\"))] { use std::fs::*; let _ = remove_file(\"/\"); }",
        "#[cfg(windows)] { use std::fs::{remove_file}; let _ = remove_file(\"/\"); }",
        "#[cfg(windows)] { extern crate libc as c; unsafe { c::unlink(std::ptr::null()) }; }",
    ] {
        let (src, listed) = door_edited("src/db.rs", "seal", line);
        let e = door_check(&src, &listed).expect_err(line);
        assert!(
            e.contains("`a use that") && e.contains("in code the door's build compiles out"),
            "{line}: {e}"
        );
    }
    // A use that does none of that: the call it leads to is written whole.
    let (src, listed) = door_edited(
        "src/db.rs",
        "seal",
        "#[cfg(windows)] { use std::path::Path; let _ = Path::new(\"/\"); }",
    );
    let e = door_check(&src, &listed).expect_err("a new region");
    assert!(!e.contains("a use that"), "{e}");
    // A function, a module whose `cfg` is inside it, and a file brought in
    // under one.
    for tail in [
        "#[cfg(not(target_os = \"linux\"))]\nfn door_probe() { let _ = std::fs::read(\"/x\"); }\n",
        "mod door_probe {\n    #![cfg(windows)]\n    pub fn f() { let _ = std::fs::read(\"/x\"); }\n}\n",
    ] {
        let src = edited("src/db.rs", |t| format!("{t}\n{tail}"));
        let e = door_check(&src, &door_listed(&root())).expect_err(tail);
        assert!(e.contains("src/db.rs:") && e.contains("compiles out"), "{tail}: {e}");
    }
    let mut src = edited("src/lib.rs", |t| {
        format!("{t}\n#[cfg(windows)]\nmod door_probe;\n")
    });
    src.insert(
        "src/door_probe.rs".into(),
        "pub fn f() {\n    let _ = std::fs::read(\"/x\");\n}\n".into(),
    );
    let e = door_check(&src, &door_listed(&root())).expect_err("a file compiled out");
    assert!(e.contains("src/door_probe.rs:2: `fs::read`"), "{e}");
    // Nothing barred: the region is counted, and a new one grows the door.
    let (src, listed) = door_edited("src/db.rs", "seal", "#[cfg(windows)] let _ = 1;");
    let e = door_check(&src, &listed).expect_err("a new region");
    assert!(e.contains("cfgout src/db.rs Db::seal: 1 > 0 listed"), "{e}");
    // Compiled in, or test code: nothing.
    for line in [
        "#[cfg(target_os = \"linux\")] let _ = 1;",
        "#[cfg(test)] let _ = std::fs::read(\"/x\");",
        "#[cfg(all(test, windows))] let _ = std::fs::read(\"/x\");",
    ] {
        let (src, listed) = door_edited("src/db.rs", "seal", line);
        door_check(&src, &listed).unwrap_or_else(|e| panic!("{line}: {e}"));
    }
}

#[test]
fn a_cfg_only_the_doors_run_sets_fails_and_so_does_a_cfg_applied_by_cfg_attr() {
    for line in [
        "#[cfg(not(clippy))] let _ = std::fs::remove_file(\"/x\");",
        "#[cfg(clippy)] let _ = 1;",
        "#[cfg(any(windows, not(clippy)))] let _ = 1;",
        "#[cfg_attr(not(clippy), allow(unused))] let _ = 1;",
        "if !cfg!(clippy) { let _ = 1; }",
    ] {
        let (src, listed) = door_edited("src/db.rs", "seal", line);
        let e = door_check(&src, &listed).expect_err(line);
        assert!(e.contains("names `clippy`"), "{line}: {e}");
    }
    // In a door module too: its compiled-out code is its own, but code
    // under `clippy` is not the door's lint's to see either.
    let (src, listed) = door_edited(
        "src/db/vault.rs",
        "sync_dir",
        "#[cfg(not(clippy))] let _ = 1;",
    );
    assert!(door_check(&src, &listed)
        .unwrap_err()
        .contains("names `clippy`"));
    let (src, listed) = door_edited(
        "src/db.rs",
        "seal",
        "#[cfg_attr(target_os = \"linux\", cfg(windows))] let _ = 1;",
    );
    let e = door_check(&src, &listed).expect_err("cfg_attr applying a cfg");
    assert!(e.contains("a cfg_attr that applies a cfg"), "{e}");
    // A lint name in a cfg_attr's attribute is not its predicate.
    let (src, listed) = door_edited(
        "src/db.rs",
        "seal",
        "#[cfg_attr(target_os = \"linux\", allow(clippy::needless_return))] let _ = 1;",
    );
    door_check(&src, &listed).unwrap_or_else(|e| panic!("{e}"));
}

#[test]
fn a_door_module_brings_in_no_file_and_its_threads_are_counted() {
    for tail in [
        "mod door_helper;\n",
        "pub(crate) mod door_helper ;\n",
        "include!(\"door_helper.rs\");\n",
    ] {
        let src = edited("src/db/vault.rs", |t| format!("{t}\n{tail}"));
        let e = door_check(&src, &door_listed(&root())).expect_err(tail);
        assert!(
            e.contains("src/db/vault.rs:") && e.contains("takes its allow with it"),
            "{tail}: {e}"
        );
    }
    // A module written in the file is the file's.
    let src = edited("src/db/vault.rs", |t| {
        format!("{t}\nmod door_helper {{}}\n")
    });
    door_check(&src, &door_listed(&root())).unwrap_or_else(|e| panic!("{e}"));
    let (src, listed) = door_edited("src/crypt.rs", "parse", "std::thread::spawn(|| {});");
    let e = door_check(&src, &listed).expect_err("a thread in a door module");
    assert!(e.contains("thread src/crypt.rs *: 2 > 1 listed"), "{e}");
}

// ---------------------------------------------------------------------
// The entry points of the plain-cost job (scripts/cost.sh): every `pub fn`
// of the inherent impls of `Reader`, `Db` and `Blob`, in whichever file of
// src/ the impl stands (an `impl super::Reader` in a submodule adds a method
// as public as one in src/db.rs), every fn of an impl of a trait for one of
// them (a trait's methods carry no `pub` and are as public as the trait),
// and every macro invoked where an item of such an impl stands (it makes
// items the lexer cannot see), outside test code, is either mapped to the
// probes that count it or listed with the reason no probe does, in
// tests/data/cost-entries.txt. A new `pub fn` in neither fails, so a read
// path nobody counts cannot be added without a line that says so; a line
// whose function has gone fails too, so the list stays the tree's. Every
// pub fn of `Db` is listed, not only its reads: a `Db` reads through
// `Deref<Target = Reader>`, `impl Db` holds no read today, and a read added
// there has to be caught by a rule the lexer can apply. What it cannot see:
// a missing row inside a probe that is named (a scan at a limit nobody
// runs), and whether a probe named for a function reaches it.

/// The self types whose `pub fn`s are entry points, each the name of one
/// type of the crate (`Reader` and `Db` in src/db.rs, `Blob` in src/blob.rs),
/// so an impl is read as theirs by the last name of its path in any file.
const ENTRY_TYPES: &[&str] = &["Reader", "Db", "Blob"];

/// The type aliases of src/, alias -> the type it names at the end of its
/// chain (an entry type's alias is read as the entry type below): a
/// `type R = Reader;` anywhere in the crate makes `impl R` an impl of
/// `Reader`, so an impl is read by the type its last name resolves to, an
/// alias of an alias included.
fn entry_aliases(src: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut named: BTreeMap<String, String> = BTreeMap::new();
    for (file, text) in src {
        if !file.starts_with("src/") || !file.ends_with(".rs") {
            continue;
        }
        let (s, _) = joined(&lex::regions(text), true);
        for (at, w) in words(&s) {
            if w != "type" {
                continue;
            }
            let k = skip_ws(&s, at + 4);
            let Some(alias) = word_at(&s, k) else {
                continue;
            };
            let Some(eq) = (k..s.len()).find(|&e| matches!(s[e], '=' | ';' | '{')) else {
                continue;
            };
            if s[eq] != '=' {
                continue;
            }
            // The target's path, to its generic arguments or its end.
            let end = (eq..s.len())
                .find(|&e| matches!(s[e], ';' | '<'))
                .unwrap_or(s.len());
            if let Some((_, last)) = words(&s[eq + 1..end]).into_iter().last() {
                named.insert(alias, last);
            }
        }
    }
    let mut out = BTreeMap::new();
    for alias in named.keys() {
        let mut t = alias.clone();
        for _ in 0..8 {
            match named.get(&t) {
                Some(next) if next != &t => t = next.clone(),
                _ => break,
            }
        }
        out.insert(alias.clone(), t);
    }
    out
}

/// The attributes that keep an item out of every build but the tests'.
const SEAM_CFG: [&str; 2] = [
    "#[cfg(feature = \"testing\")]",
    "#[cfg(all(debug_assertions, feature = \"testing\"))]",
];

/// Every entry point, as `Type::name`, with the file it is in. An impl of a
/// trait for one of the impl's own generic parameters -- `impl<T:
/// Deref<Target = Reader>> ReadFast for T` -- is an impl for every type the
/// bound admits, the entry types among them, and its fns are named `*::`.
/// One under the tests' feature (`SEAM_CFG`) is in no library that ships, and
/// `cost` counts none: it is no entry point.
fn entry_points(src: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let aliases = entry_aliases(src);
    let mut out = BTreeMap::new();
    for (file, text) in src {
        if !file.starts_with("src/") || !file.ends_with(".rs") {
            continue;
        }
        let lines = lex::regions(text);
        let raw: Vec<&str> = text.lines().map(str::trim).collect();
        // Whether the item that opens on a line is under the tests' feature
        // by an attribute of its own.
        let seam = |line: usize| {
            (raw[..line].iter().rev())
                .take_while(|l| l.starts_with("#[") || l.starts_with("//"))
                .any(|l| SEAM_CFG.contains(l))
        };
        let (s, line_of) = joined(&lines, true);
        for (at, name, generics) in impls(&s) {
            let Some(open) = (at..s.len()).find(|&k| s[k] == '{') else {
                continue;
            };
            // A trait's methods are as public as the trait, and carry no
            // `pub` of their own: in an impl of a trait for the type, every
            // fn is an entry point, named with the trait.
            let tr = impl_trait(&s, at, open);
            // Rust has no inherent impl for a type parameter, so a self
            // type that is one of the impl's parameters is a trait's.
            let name = if generics.contains(&name) {
                "*".to_string()
            } else {
                aliases.get(&name).cloned().unwrap_or(name)
            };
            if name != "*" && !ENTRY_TYPES.contains(&name.as_str()) {
                continue;
            }
            if seam(line_of[at]) {
                continue;
            }
            let close = close_of(&s, open);
            let mut depth = 0i32;
            let mut k = open + 1;
            while k < close {
                match s[k] {
                    '{' | '(' | '[' => depth += 1,
                    '}' | ')' | ']' => depth -= 1,
                    _ => {}
                }
                if depth == 0 && !lines[line_of[k]].test && !seam(line_of[k]) {
                    let w = word_at(&s, k);
                    let fname = match (&tr, w.as_deref()) {
                        (None, Some("pub")) => pub_fn_name(&s, k + 3),
                        (Some(_), Some("fn")) => word_at(&s, skip_ws(&s, k + 2)),
                        _ => None,
                    };
                    if let Some(f) = fname {
                        let at = tr.as_ref().map_or(String::new(), |t| format!("{t}::"));
                        out.insert(format!("{name}::{at}{f}"), file.clone());
                    }
                    // A macro invoked where an item stands makes items no
                    // lexer can see: it is an entry point of its own name,
                    // `Type::name!`, listed with what it makes.
                    if let Some(m) = w.as_deref() {
                        let after = skip_ws(&s, k + m.chars().count());
                        if s.get(after) == Some(&'!')
                            && matches!(s.get(skip_ws(&s, after + 1)), Some('(' | '{' | '['))
                        {
                            out.insert(format!("{name}::{m}!"), file.clone());
                        }
                    }
                }
                k += 1;
            }
        }
    }
    out
}

/// The trait of an impl whose header runs from `at` to its body at `open`
/// -- `impl<G> path::Trait<A> for Type` -- by its last name before `for`,
/// or None for an inherent impl.
fn impl_trait(s: &[char], at: usize, open: usize) -> Option<String> {
    let mut d = 0i32;
    let mut last = None;
    let mut k = at + 4;
    while k < open {
        match s[k] {
            '<' => d += 1,
            '>' if s[k - 1] != '-' => d -= 1,
            _ => {}
        }
        if let Some(w) = word_at(s, k) {
            let n = w.chars().count();
            if d == 0 {
                if w == "for" {
                    return last;
                }
                if w == "where" {
                    return None;
                }
                last = Some(w);
            }
            k += n;
            continue;
        }
        k += 1;
    }
    None
}

/// The name of the fn a bare `pub` (ending before `k`) declares: `pub fn`,
/// with `const`, `unsafe`, `async` or `extern "C"` between; never
/// `pub(crate)` and the like, which no caller outside the crate reaches.
fn pub_fn_name(s: &[char], k: usize) -> Option<String> {
    let mut k = skip_ws(s, k);
    loop {
        let w = word_at(s, k)?;
        k = skip_ws(s, k + w.chars().count());
        match w.as_str() {
            "const" | "unsafe" | "async" | "extern" => {
                // An ABI string is blanked in the flat text.
                continue;
            }
            "fn" => return word_at(s, k),
            _ => return None,
        }
    }
}

/// The probes scripts/cost.sh has: its `probe` table's names, and the
/// default list a run without names counts.
fn cost_probes(root: &Path) -> Result<(BTreeSet<String>, BTreeSet<String>), String> {
    let text = std::fs::read_to_string(root.join("scripts/cost.sh"))
        .map_err(|e| format!("scripts/cost.sh: {e}"))?;
    let mut table = BTreeSet::new();
    let mut default = BTreeSet::new();
    let mut in_probe = false;
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with("probe() {") {
            in_probe = true;
            continue;
        }
        if in_probe {
            if t == "}" {
                in_probe = false;
            } else if let Some((name, rest)) = t.split_once(") echo \"") {
                if !name.is_empty() && !rest.is_empty() && !name.starts_with('*') {
                    table.insert(name.to_string());
                }
            }
        }
        if let Some(rest) = t.strip_prefix("PROBES=${*:-") {
            let list = rest
                .strip_suffix('}')
                .ok_or("PROBES' default does not close")?;
            default.extend(list.split_whitespace().map(String::from));
        }
    }
    if table.is_empty() || default.is_empty() {
        return Err("scripts/cost.sh: no probe table or no default list read".into());
    }
    Ok((table, default))
}

/// tests/data/cost-entries.txt, as `Type::name` -> what it says: the
/// probes, or none and a reason.
fn entries_parse(text: &str) -> Result<BTreeMap<String, (Vec<String>, String)>, String> {
    let mut out = BTreeMap::new();
    for (n, line) in text.lines().enumerate() {
        let ln = n + 1;
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let f: Vec<&str> = line.split('\t').collect();
        const SHAPE: &str = "not `Type::fn<TAB>probes` or `Type::fn<TAB>-<TAB>reason`";
        let (name, probes, reason) = match f.as_slice() {
            [name, probes] => (*name, *probes, ""),
            [name, "-", reason] => (*name, "-", *reason),
            _ => return Err(format!("line {ln}: {SHAPE}: {line}")),
        };
        let probes: Vec<String> = if probes == "-" {
            if reason.trim().is_empty() {
                return Err(format!(
                    "line {ln}: {name} is counted by no probe and gives no reason"
                ));
            }
            Vec::new()
        } else {
            let p: Vec<String> = probes.split(',').map(|p| p.trim().to_string()).collect();
            if p.iter().any(|p| p.is_empty()) {
                return Err(format!("line {ln}: {name}: an empty probe name"));
            }
            p
        };
        if out
            .insert(name.to_string(), (probes, reason.to_string()))
            .is_some()
        {
            return Err(format!("line {ln}: {name} is listed twice"));
        }
    }
    Ok(out)
}

fn entries_check(
    src: &BTreeMap<String, String>,
    listed: &str,
    probes: &(BTreeSet<String>, BTreeSet<String>),
) -> Result<(), String> {
    let found = entry_points(src);
    let listed = entries_parse(listed)?;
    let mut errs = Vec::new();
    for (f, file) in &found {
        if !listed.contains_key(f) {
            errs.push(format!(
                "{file}: pub fn {f} is on no line of tests/data/cost-entries.txt: name the probes of scripts/cost.sh that count it, or `-` and the reason none does"
            ));
        }
    }
    for (f, (ps, _)) in &listed {
        if !found.contains_key(f) {
            errs.push(format!(
                "tests/data/cost-entries.txt: {f} is no pub fn of the tree"
            ));
        }
        for p in ps {
            if !probes.0.contains(p) {
                errs.push(format!(
                    "tests/data/cost-entries.txt: {f} names `{p}`, no probe of scripts/cost.sh"
                ));
            } else if !probes.1.contains(p) {
                errs.push(format!("tests/data/cost-entries.txt: {f} names `{p}`, which scripts/cost.sh does not run by default"));
            }
        }
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(errs.join("\n"))
    }
}

fn cost_entries(root: &Path) -> String {
    std::fs::read_to_string(root.join("tests/data/cost-entries.txt"))
        .expect("tests/data/cost-entries.txt reads")
}

#[test]
fn every_entry_point_is_counted_by_a_probe_or_says_why_not() {
    let root = root();
    let probes = cost_probes(&root).unwrap_or_else(|e| panic!("{e}"));
    if let Err(e) = entries_check(&sources(&root), &cost_entries(&root), &probes) {
        panic!("the plain-cost job's entry points:\n{e}");
    }
}

/// A seam of the tests' feature is no entry point, alone or in an impl under
/// it; its neighbour, and the twin a build without the feature has, are.
#[test]
fn a_seam_of_the_tests_is_no_entry_point() {
    let seam = "#[cfg(feature = \"testing\")]";
    let found = |text: String| {
        let src = BTreeMap::from([("src/db.rs".to_string(), text)]);
        entry_points(&src).into_keys().collect::<Vec<_>>()
    };
    let within = |fns: &str| found(format!("impl Db {{\n{fns}\n}}\n"));
    let a = "pub fn a(&self) {}";
    let b = "pub fn b(&self) {}";
    assert_eq!(within(&format!("{seam}\n{a}\n{b}")), ["Db::b"]);
    let noted = format!("/// It.\n{seam}\n#[inline]\n// so\n{a}\n\n{b}");
    assert_eq!(within(&noted), ["Db::b"]);
    let both = "#[cfg(all(debug_assertions, feature = \"testing\"))]";
    assert!(within(&format!("{both}\n{a}")).is_empty());
    let not = "#[cfg(not(feature = \"testing\"))]";
    assert_eq!(
        within(&format!("{seam}\n{b}\n{not}\n{b}\n{a}")),
        ["Db::a", "Db::b"]
    );
    let imp = format!("{seam}\nimpl Db {{\n{a}\n}}\nimpl Db {{\n{b}\n}}\n");
    assert_eq!(found(imp), ["Db::b"]);
}

#[test]
fn a_new_entry_point_on_no_line_fails() {
    let root = root();
    let probes = cost_probes(&root).unwrap();
    let listed = cost_entries(&root);
    for (file, header, name) in [
        ("src/db.rs", "impl Reader {\n", "Reader::cost_red_entry"),
        ("src/db.rs", "impl Db {\n", "Db::cost_red_entry"),
        (
            "src/blob.rs",
            "impl<B: Bytes> Blob<B> {\n",
            "Blob::cost_red_entry",
        ),
    ] {
        for decl in [
            "pub fn cost_red_entry(&self) {}",
            "pub const fn cost_red_entry(&self) {}",
            "pub unsafe fn cost_red_entry(&self) {}",
            "#[inline]\n    pub fn cost_red_entry(&self) {}",
        ] {
            let src = edited(file, |t| {
                assert!(t.contains(header), "{file} has `{header}`");
                t.replacen(header, &format!("{header}    {decl}\n"), 1)
            });
            let e = entries_check(&src, &listed, &probes).expect_err(decl);
            assert!(
                e.contains(&format!("pub fn {name} is on no line")),
                "{decl}: {e}"
            );
        }
    }
    // An impl in another module of the crate, by any path to the type.
    for (file, imp, name) in [
        (
            "src/db/zfile.rs",
            "impl super::Reader",
            "Reader::cost_red_entry",
        ),
        (
            "src/db/vault.rs",
            "impl crate::db::Db",
            "Db::cost_red_entry",
        ),
        (
            "src/db/zpages.rs",
            "impl<B: crate::bytes::Bytes> crate::blob::Blob<B>",
            "Blob::cost_red_entry",
        ),
    ] {
        let src = edited(file, |t| {
            format!("{t}\n{imp} {{\n    pub fn cost_red_entry(&self) {{}}\n}}\n")
        });
        let e = entries_check(&src, &listed, &probes).expect_err(file);
        assert!(
            e.contains(&format!("{file}: pub fn {name} is on no line")),
            "{file}: {e}"
        );
    }
    // A method of a trait implemented for the type, which carries no `pub`
    // and is as public as the trait; and a macro invoked where an item
    // stands, whose items no lexer sees.
    for (file, add, name) in [
        (
            "src/db.rs",
            "pub trait ReadFast {\n    fn get_fast(&self, k: &[u8]) -> bool;\n}\nimpl ReadFast for Reader {\n    fn get_fast(&self, k: &[u8]) -> bool {\n        self.read_all(k, |_| ()).is_ok()\n    }\n}\n",
            "Reader::ReadFast::get_fast",
        ),
        (
            "src/blob.rs",
            "impl<B: Bytes> crate::db::ReadFast for Blob<B> {\n    fn get_fast(&self, _: &[u8]) -> bool {\n        true\n    }\n}\n",
            "Blob::ReadFast::get_fast",
        ),
    ] {
        let src = edited(file, |t| format!("{t}\n{add}"));
        let e = entries_check(&src, &listed, &probes).expect_err(name);
        assert!(e.contains(&format!("pub fn {name} is on no line")), "{name}: {e}");
    }
    // An impl that names the type by no name of its own: a trait implemented
    // for every type a bound admits, `Reader` among them, and an inherent
    // impl through an alias of the type, in the file or another, an alias of
    // an alias included.
    for (file, add, name) in [
        (
            "src/db.rs",
            "pub trait ReadFast {\n    fn get_fast(&self, k: &[u8]) -> bool;\n}\nimpl<T: std::ops::Deref<Target = Reader>> ReadFast for T {\n    fn get_fast(&self, k: &[u8]) -> bool {\n        self.read_all(k, |_| ()).is_ok()\n    }\n}\n",
            "*::ReadFast::get_fast",
        ),
        (
            "src/db.rs",
            "pub type R = Reader;\nimpl R {\n    pub fn cost_red_entry(&self) {}\n}\n",
            "Reader::cost_red_entry",
        ),
        (
            "src/db/vault.rs",
            "pub type R2 = crate::db::Db;\npub(crate) type R3 = R2;\nimpl R3 {\n    pub fn cost_red_entry(&self) {}\n}\n",
            "Db::cost_red_entry",
        ),
        (
            "src/blob.rs",
            "type Bl<B> = Blob<B>;\nimpl<B: Bytes> Bl<B> {\n    pub fn cost_red_entry(&self) {}\n}\n",
            "Blob::cost_red_entry",
        ),
    ] {
        let src = edited(file, |t| format!("{t}\n{add}"));
        let e = entries_check(&src, &listed, &probes).expect_err(name);
        assert!(e.contains(&format!("pub fn {name} is on no line")), "{name}: {e}");
    }
    // An alias of another type is not an entry type, and an impl of a trait
    // for a generic parameter of the type's own is the type's.
    for add in [
        "pub type R = Vec<Reader>;\nimpl Foo for R {\n    fn f(&self) {}\n}\n",
        "impl<B: Bytes> Wrapper<B> {\n    pub fn cost_red_entry(&self) {}\n}\n",
    ] {
        let src = edited("src/blob.rs", |t| format!("{t}\n{add}"));
        entries_check(&src, &listed, &probes).unwrap_or_else(|e| panic!("{add}: {e}"));
    }
    for invoke in [
        "gen!(cost_red_entry);",
        "gen! {cost_red_entry}",
        "gen ! [cost_red_entry];",
    ] {
        let src = edited("src/db.rs", |t| {
            let t =
                format!("macro_rules! gen {{ ($n:ident) => {{ pub fn $n(&self) {{}} }} }}\n{t}");
            t.replacen(
                "impl Reader {\n",
                &format!("impl Reader {{\n    {invoke}\n"),
                1,
            )
        });
        let e = entries_check(&src, &listed, &probes).expect_err(invoke);
        assert!(
            e.contains("pub fn Reader::gen! is on no line"),
            "{invoke}: {e}"
        );
    }
    // Not entry points: a fn of the crate's own, a fn in test code, a fn
    // nested in a method, a macro inside a method, and a pub fn of another
    // type.
    for decl in [
        "pub(crate) fn cost_red_entry(&self) {}",
        "pub(super) fn cost_red_entry(&self) {}",
        "fn cost_red_entry(&self) {}",
        "#[cfg(test)]\n    pub fn cost_red_entry(&self) {}",
        "fn outer(&self) { pub fn cost_red_entry() {} }",
        "fn outer(&self) { let _ = format!(\"{}\", 1); }",
    ] {
        let src = edited("src/db.rs", |t| {
            t.replacen(
                "impl Reader {\n",
                &format!("impl Reader {{\n    {decl}\n"),
                1,
            )
        });
        entries_check(&src, &listed, &probes).unwrap_or_else(|e| panic!("{decl}: {e}"));
    }
    let src = edited("src/db.rs", |t| {
        format!("{t}\nimpl Options {{\n    pub fn cost_red_entry(&self) {{}}\n}}\n")
    });
    entries_check(&src, &listed, &probes).unwrap_or_else(|e| panic!("another type: {e}"));
}

#[test]
fn a_line_the_tree_or_the_job_does_not_have_fails() {
    let root = root();
    let probes = cost_probes(&root).unwrap();
    let src = sources(&root);
    let listed = cost_entries(&root);
    let e = entries_check(
        &src,
        &format!("{listed}Reader::cost_red_gone\tread\n"),
        &probes,
    )
    .expect_err("a line for no fn");
    assert!(e.contains("Reader::cost_red_gone is no pub fn"), "{e}");
    let line = "Reader::read_all\t";
    let at = listed.find(line).expect("read_all is listed");
    let edit = |with: &str| {
        let end = at + listed[at..].find('\n').unwrap();
        format!("{}{line}{with}{}", &listed[..at], &listed[end..])
    };
    let e =
        entries_check(&src, &edit("read,no_such_probe"), &probes).expect_err("an unknown probe");
    assert!(e.contains("names `no_such_probe`, no probe"), "{e}");
    let e = entries_check(&src, &edit("-\t  "), &probes).expect_err("no reason");
    assert!(e.contains("gives no reason"), "{e}");
    let e = entries_check(&src, &format!("{listed}Reader::read_all\tread\n"), &probes)
        .expect_err("a second line");
    assert!(e.contains("listed twice"), "{e}");
    let e = entries_check(&src, &format!("{listed}Reader::read_all read\n"), &probes)
        .expect_err("a line without its tab");
    assert!(e.contains("not `Type::fn<TAB>probes`"), "{e}");
    // A probe in the table that a run without names skips.
    let narrowed = (
        probes.0.clone(),
        probes.1.iter().filter(|p| *p != "read").cloned().collect(),
    );
    let e = entries_check(&src, &listed, &narrowed).expect_err("a probe not run by default");
    assert!(
        e.contains("names `read`, which scripts/cost.sh does not run by default"),
        "{e}"
    );
}

/// Where a probe the cost count runs could open a store that reads the
/// platform's memory: `cost` is scripts/cost.sh, `suite` the suite's engines,
/// `probes` each probe's binary and source. Each names every set of defaults
/// it opens with beside the stated memory, and what it opens by the suite's
/// arm is stated there.
fn unstated_memory(cost: &str, suite: &str, probes: &[(String, String)]) -> Vec<String> {
    let mut bad = Vec::new();
    // One command runs a probe, and its environment is the one it names.
    let run = (cost.split_once(" && env -i ")).and_then(|r| r.1.split_once(" --tool=callgrind "));
    if !run.is_some_and(|r| {
        r.0.contains(" SUPDB_MEMORY_BUDGET=8589934592 ") && !r.1.contains("--tool=callgrind")
    }) {
        bad.push("scripts/cost.sh: a probe's run states no memory".to_string());
    }
    if !suite
        .contains("\n        opts.memory_budget = memory_budget_env().or(opts.memory_budget);\n")
    {
        bad.push("bench/src/engines.rs: an arm's options take no stated memory".to_string());
    }
    for (name, text) in probes {
        let code: String = (text.lines())
            .filter(|l| !l.trim_start().starts_with("//"))
            .map(|l| l.replace("SegmentOptions::default()", "") + "\n")
            .collect();
        let made = code.matches("Options::default()").count()
            - code.matches("Options::default().inline_bytes").count();
        let set = "memory_budget: supdb_bench::engines::memory_budget_env(),";
        let stated = code.matches(set).count();
        if made != stated || code.matches("memory_budget:").count() != stated {
            bad.push(format!(
                "bench/examples/{name}.rs: {made} sets of options and {stated} with the memory stated"
            ));
        }
    }
    bad
}

/// Every probe's store is sized by a stated memory, not by what else the
/// machine holds: read, a function nobody changed gains by the count's
/// neighbours.
#[test]
fn no_probe_of_the_cost_count_reads_the_platforms_memory() {
    let read = |p: &str| std::fs::read_to_string(root().join(p)).expect("a source reads");
    let (cost, suite) = (read("scripts/cost.sh"), read("bench/src/engines.rs"));
    // `NAME) echo "OPS|TOGGLE|BINARY|ARGS" ;;`
    let mut names: Vec<String> = (cost.lines())
        .filter_map(|l| l.trim().split_once(") echo \""))
        .filter_map(|(_, spec)| spec.split('|').nth(2).map(str::to_string))
        .collect();
    names.sort();
    names.dedup();
    assert!(names.len() >= 9, "{names:?}");
    let probes: Vec<_> = (names.into_iter())
        .map(|n| (n.clone(), read(&format!("bench/examples/{n}.rs"))))
        .collect();
    assert_eq!(
        unstated_memory(&cost, &suite, &probes),
        Vec::<String>::new()
    );
    // Red: the run, the suite and a probe without it, a probe with a memory
    // of its own, and one that opens a second store by the defaults alone.
    let of = |from: &str, to: &str, text: &str| {
        assert!(text.contains(from), "{from}");
        text.replacen(from, to, 1)
    };
    let e = unstated_memory(
        &of(" SUPDB_MEMORY_BUDGET=8589934592", "", &cost),
        &suite,
        &probes,
    );
    assert_eq!(e.len(), 1, "{e:?}");
    let e = unstated_memory(&of(" && env -i ", " && env ", &cost), &suite, &probes);
    assert_eq!(e.len(), 1, "{e:?}");
    let e = unstated_memory(
        &cost,
        &of("memory_budget = memory_budget_env()", "x = 1", &suite),
        &probes,
    );
    assert_eq!(e.len(), 1, "{e:?}");
    let work = probes
        .iter()
        .position(|p| p.0 == "work_probe")
        .expect("a probe");
    let set = "supdb_bench::engines::memory_budget_env()";
    let field = format!("        memory_budget: {set},\n");
    for (from, to) in [
        (field.as_str(), ""),
        (set, "Some(16 << 30)"),
        (
            "fn main() {",
            "fn main() { let _ = Db::create(\"x\", Options::default());",
        ),
    ] {
        let mut probes = probes.clone();
        probes[work].1 = of(from, to, &probes[work].1);
        let e = unstated_memory(&cost, &suite, &probes);
        assert_eq!(e.len(), 1, "{to}: {e:?}");
        assert!(e[0].contains("work_probe"), "{e:?}");
    }
}

#[test]
fn the_cost_job_names_its_probes_as_the_test_reads_them() {
    let (table, default) = cost_probes(&root()).unwrap();
    for p in [
        "read",
        "read_z",
        "read_s",
        "scan",
        "scan_long",
        "scan_z",
        "scan_s",
        "scan_long_s",
        "seal",
        "scan_at",
        "merge",
    ] {
        assert!(
            table.contains(p) && default.contains(p),
            "{p}: {table:?} {default:?}"
        );
    }
    assert!(!table.contains("*"), "the fallthrough is no probe");
}

// CI runs scripts/check.sh's groups. These hold what would let a check
// stop running or a red one pass: a group no job runs, a tier's limit
// loosened, a job or a step skipped or its failure ignored, the triggers,
// the machines main shares its work among, an action not pinned, and the one
// workflow that deletes. Its other shape is free.

/// The workflows a merge waits for or starts, with those main.yml calls: a
/// condition or a shell of a step's own there decides whether a check runs.
const CI_HELD: &[&str] = &[
    "ci.yml",
    "main.yml",
    "main-green.yml",
    "cost.yml",
    "fuzz.yml",
    "guided.yml",
];

/// When ci.yml and main-green.yml run, whole: a branch or a path named under
/// `pull_request` is a request they do not run on.
const CI_ON: &[(&str, &str)] = &[
    (
        "ci.yml",
        "on:
  pull_request:
    types: [opened, synchronize, reopened, edited]
  workflow_dispatch:",
    ),
    (
        "main-green.yml",
        "on:
  pull_request:
    types: [opened, reopened, synchronize, labeled, unlabeled]
  workflow_run:
    workflows: [main]
    types: [completed]
    branches: [main]",
    ),
];

/// The lines a gate rests on: the file, the job (none for the file's head),
/// the line, and what stops being checked without it. An environment's name
/// here has the one value in every workflow a merge waits for or starts.
const CI_LINES: &[(&str, &str, &str, &str)] = &[
    (
        "main-green.yml",
        "post",
        "        run: sh scripts/main-green.sh post",
        "its exit and its status are what a merge waits for",
    ),
    (
        "ci.yml",
        "lists",
        "          SUPDB_PR_BASE: ${{ github.event.pull_request.base.sha }}",
        "against itself a tree raises nothing",
    ),
    (
        "ci.yml",
        "perf",
        "          SUPDB_PR_BASE: ${{ github.event.pull_request.base.sha }}",
        "against itself a tree is no slower",
    ),
    (
        "main.yml",
        "perf",
        "          INPUT_BASE: ${{ inputs.base }}",
        "set to anything else it hides the last green run",
    ),
    (
        "main.yml",
        "lists",
        "          INPUT_BASE: ${{ inputs.base }}",
        "as perf's",
    ),
    (
        "cost.yml",
        "cost",
        "          INPUT_BASE: ${{ inputs.base }}",
        "as perf's",
    ),
    (
        "cost.yml",
        "cost-red",
        "          COST_RED_STEPS: ${{ matrix.steps }}",
        "one leg's steps on every machine leave the others unrun",
    ),
    (
        "main.yml",
        "perf",
        "          PERF_SHARD: ${{ matrix.shard }}",
        "one share on every machine leaves the rest unrun",
    ),
    (
        "main.yml",
        "tsan",
        "          SAN_LEG: ${{ matrix.leg }}",
        "one leg on every machine leaves the others unrun",
    ),
    (
        "main.yml",
        "asan",
        "          SAN_LEG: ${{ matrix.leg }}",
        "as the tsan job's",
    ),
    (
        "main.yml",
        "",
        "  cancel-in-progress: false",
        "a merge would end the run of the one before it",
    ),
    (
        "main.yml",
        "",
        "run-name: ${{ inputs.base && format('against {0}', inputs.base) || '' }}",
        "scripts/main-green.sh knows a look against another base by it",
    ),
    (
        "main.yml",
        "test",
        "        runner: [ubuntu-24.04, ubuntu-24.04-arm, macos-latest]",
        "a platform's tests run nowhere else",
    ),
    (
        "main.yml",
        "test",
        "    runs-on: ${{ matrix.runner }}",
        "the platforms are the matrix's",
    ),
    (
        "main.yml",
        "test",
        "        groups: [build test, stride ships, onefile lint]",
        "these groups run on ARM and on macOS nowhere else",
    ),
    (
        "main.yml",
        "suite",
        "        runner: [ubuntu-24.04, ubuntu-24.04-arm, macos-latest]",
        "the suite's tests on a platform run nowhere else",
    ),
    (
        "main.yml",
        "suite",
        "    runs-on: ${{ matrix.runner }}",
        "the suite's platforms are the matrix's",
    ),
    (
        "main.yml",
        "cipher",
        "        runner: [ubuntu-24.04, ubuntu-24.04-arm]",
        "each architecture has its own cipher code",
    ),
    (
        "main.yml",
        "cipher",
        "    runs-on: ${{ matrix.runner }}",
        "the architectures are the matrix's",
    ),
    (
        "fuzz.yml",
        "sets",
        "          sets=$(sh scripts/fuzz.sh sets | jq -R . | jq -sc .)",
        "a set the script gains is one the workflow runs",
    ),
    (
        "fuzz.yml",
        "fuzz",
        "        set: ${{ fromJSON(needs.sets.outputs.sets) }}",
        "as the line above",
    ),
    (
        "fuzz.yml",
        "fuzz",
        "          FUZZ_RUN: ${{ github.run_id }}",
        "a run's number counts from one in each workflow, and its seeds repeat",
    ),
    (
        "guided.yml",
        "targets",
        "          targets=$(sh scripts/guided.sh targets | jq -R . | jq -sc .)",
        "a target the script gains is one the workflow runs",
    ),
    (
        "guided.yml",
        "guided",
        "        target: ${{ fromJSON(needs.targets.outputs.targets) }}",
        "as the line above",
    ),
];

/// The groups no workflow a merge waits for or starts runs, each with why.
const CI_NOT_RUN: &[(&str, &str)] = &[
    ("pair", "a pairing of named arms, by hand: pair.yml"),
    (
        "cover",
        "red on main until its list is made again (ROADMAP.md), by hand: cover.yml",
    ),
    (
        "cost",
        "by hand: its halves, cost-red and cost-count, run side by side in cost.yml",
    ),
];

/// prune.yml, which deletes branches: its lines but comments and blank ones.
const PRUNE: &str = "name: prune
on:
  workflow_dispatch:
    inputs:
      delete:
        description: Delete the branches (false only lists them)
        type: boolean
        default: false
permissions:
  contents: write
  pull-requests: read
jobs:
  prune:
    runs-on: ubuntu-24.04
    timeout-minutes: 10
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1
        with:
          fetch-depth: 0
      - run: sh scripts/prune.sh origin \"$GITHUB_REPOSITORY\" \"$PRUNE_DELETE\"
        env:
          GH_TOKEN: ${{ github.token }}
          PRUNE_DELETE: ${{ inputs.delete }}
";

fn workflow(name: &str) -> String {
    let p = root().join(".github/workflows").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// A workflow's lines without its comments and blank ones.
fn bare(yaml: &str) -> Vec<&str> {
    yaml.lines()
        .map(str::trim_end)
        .filter(|l| !l.trim_start().is_empty() && !l.trim_start().starts_with('#'))
        .collect()
}

/// The text of each job of a workflow, by name.
fn jobs_of(yaml: &str) -> BTreeMap<String, Vec<&str>> {
    let mut out: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    let mut job = None;
    for l in bare(yaml).into_iter().skip_while(|l| *l != "jobs:").skip(1) {
        let name = l
            .strip_prefix("  ")
            .filter(|r| !r.starts_with(' '))
            .and_then(|r| r.strip_suffix(':'));
        if let Some(n) = name {
            job = Some(n.to_string());
            out.insert(n.to_string(), Vec::new());
        } else if let Some(j) = &job {
            out.get_mut(j).expect("a job").push(l);
        }
    }
    out
}

/// What decides the key of a job's build cache: its workflow's environment,
/// its image, what its steps run before the cache's own (the toolchains they
/// install are in the key), and that step, less where it is saved.
fn cache_key<'a>(yaml: &'a str, job: &str) -> Vec<&'a str> {
    let head = bare(yaml);
    let env = head.iter().skip_while(|l| **l != "env:");
    let mut key: Vec<&str> = env.take_while(|l| **l != "jobs:").copied().collect();
    let body = jobs_of(yaml).remove(job).unwrap_or_default();
    let cache = "      - uses: Swatinem/rust-cache@";
    let at = body.iter().position(|l| l.starts_with(cache));
    let Some(at) = at else {
        return Vec::new();
    };
    key.extend(body[..at].iter().filter(|l| {
        l.starts_with("    runs-on: ")
            || l.starts_with("        run: ") && !l.contains("SUPDB_TIER_START")
    }));
    key.push(body[at]);
    key.extend(
        body[at + 1..]
            .iter()
            .take_while(|l| !l.starts_with("      - "))
            .filter(|l| !l.starts_with("          save-if: ")),
    );
    key
}

/// scripts/check.sh's groups, by its case's labels.
fn check_groups(sh: &str) -> BTreeSet<String> {
    sh.lines()
        .skip_while(|l| *l != "  case \"$g\" in")
        .filter_map(|l| l.strip_prefix("    ")?.strip_suffix(')'))
        .filter(|l| !l.starts_with(' ') && *l != "*")
        .map(str::to_string)
        .collect()
}

/// scripts/cost-red.sh's steps, by the functions that hold them.
fn red_steps(red: &str) -> BTreeSet<String> {
    red.lines()
        .filter_map(|l| l.strip_prefix("step_")?.strip_suffix("() {"))
        .map(str::to_string)
        .collect()
}

/// The words of a line `NAME="..."` of a script.
fn check_list(sh: &str, name: &str) -> BTreeSet<String> {
    let l = sh
        .lines()
        .find_map(|l| l.strip_prefix(name)?.strip_prefix("=\"")?.strip_suffix('"'))
        .unwrap_or_else(|| panic!("a script has no line {name}=\"...\""));
    // `perf=20m` is the group perf, for that long.
    l.split_whitespace()
        .map(|g| g.split('=').next().unwrap_or(g).to_string())
        .collect()
}

/// The `run` steps of a workflow with a pipe and no `pipefail`, whose exit is
/// the last command's: a pipe outside quotes, and one of a `case` pattern
/// (`a|b) ... ;;`) aside.
fn piped(yaml: &str) -> Vec<String> {
    let lines = bare(yaml);
    let indent = |l: &str| l.len() - l.trim_start_matches([' ', '-']).len();
    let mut out = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        let Some(run) = l.trim_start_matches([' ', '-']).strip_prefix("run: ") else {
            continue;
        };
        let body: Vec<&str> = (lines[i + 1..].iter().copied())
            .take_while(|b| run.starts_with(['|', '>']) && indent(b) > indent(l))
            .collect();
        let text = if body.is_empty() {
            run.to_string()
        } else {
            body.join("\n")
        };
        // A substitution in double quotes runs, and what single quotes hold
        // does not.
        let (mut code, mut quote) = (String::new(), None);
        for c in text.chars() {
            match (c, quote) {
                ('\'' | '"', None) => quote = Some(c),
                (_, Some(q)) if q == c => quote = None,
                ('\n', _) | (_, None | Some('"')) => code.push(c),
                _ => {}
            }
        }
        let failing = text.lines().any(|l| {
            let l = l.trim_start();
            l.starts_with("set -") && l.contains("o pipefail")
        });
        let pipe = code.lines().find(|l| {
            let one = l.replace("||", "").replace("%%|", "").replace("##*|", "");
            one.contains('|') && !l.contains(";;")
        });
        if let Some(l) = pipe.filter(|_| !failing) {
            out.push(l.trim().to_string());
        }
    }
    out
}

/// What is wrong with a sanitizer's legs, in the words of scripts/sanbins.py:
/// a binary a leg names is run once, whole or in all its parts, and one leg
/// runs every other, by leaving out just those. The red inputs run where a leg
/// names them, `reds` times over the legs.
fn leg_errors(legs: &[&str], reds: usize) -> Vec<String> {
    let mut errs = Vec::new();
    let (mut run, mut rest) = (BTreeMap::<&str, BTreeSet<&str>>::new(), Vec::new());
    let mut red = 0;
    for leg in legs {
        let words = || leg.split(' ').filter(|w| *w != "red");
        red += leg.split(' ').count() - words().count();
        if words().next() == Some("but") {
            rest.push(words().skip(1).collect::<Vec<_>>());
            continue;
        }
        let mut words = words().peekable();
        while let Some(b) = words.next() {
            let part = words.next_if(|w| w.contains('/')).unwrap_or("1/1");
            if !run.entry(b).or_default().insert(part) {
                errs.push(format!("{b} {part} is in two legs"));
            }
        }
    }
    if red != reds {
        errs.push(format!("{red} legs run the red inputs, not {reds}"));
    }
    for (b, parts) in &run {
        let of = |p: &&str| p.split_once('/').and_then(|(_, n)| n.parse().ok());
        let n: usize = parts.first().and_then(of).unwrap_or(0);
        let whole: Vec<String> = (1..=n).map(|k| format!("{k}/{n}")).collect();
        if n == 0 || *parts != whole.iter().map(String::as_str).collect() {
            errs.push(format!("{b}: the parts {parts:?} are not the whole of it"));
        }
        if *b != "lib" && !root().join(format!("tests/{b}.rs")).is_file() {
            errs.push(format!("{b} is no test binary"));
        }
    }
    let named: Vec<&str> = run.into_keys().collect();
    for r in &mut rest {
        r.sort_unstable();
    }
    if rest != [named.clone()] {
        errs.push(format!(
            "the legs of every other binary leave out {rest:?}, and the others name {named:?}"
        ));
    }
    errs
}

/// The test files no group of the `ci` tier runs: each is of a store under a
/// cipher, which main's `cipher` and `stride` run.
const MAIN_ALONE: &[&str] = &["cipher_pages", "cipher_waits", "keydump"];

/// A script's commands, a line each: one carried on by a backslash is one, and
/// a comment is none.
fn command_lines(sh: &str) -> Vec<String> {
    let whole = sh.replace("\\\n", " ");
    let lines = whole.lines().map(str::trim);
    lines
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect()
}

/// The first part of the unit tests, which is all but what the second runs.
const UNIT_ONE: &str = "unit_tests unit \"$(printf -- ' --skip %s' $UNIT_TWO)\"";

/// The commands of a script of checks that cannot fail, or leave a part out.
fn loose_lines(sh: &str) -> Vec<String> {
    let loose = |l: &String| {
        let clippy = l.contains("cargo clippy ") || l.starts_with("clippy ");
        l.contains("|| true")
            || l.contains("|| :")
            || l.contains("--skip") && !l.starts_with("UNIT_BUT=") && l != UNIT_ONE
            || clippy && !l.starts_with("clippy()") && !l.contains(" -- -D warnings")
            || l.contains("cargo clippy ") && !l.contains(" --locked ")
            || l.contains("cargo doc") && !l.starts_with("RUSTDOCFLAGS=\"-D warnings\" ")
    };
    command_lines(sh).into_iter().filter(loose).collect()
}

/// What is wrong with the groups of scripts/check.sh as they are written: a
/// command that cannot fail, a group of none, and a file of tests/ no group of
/// the `ci` tier runs whole, in the shape a store has by default and on the
/// build it is compiled in.
fn group_errors(sh: &str) -> Vec<String> {
    let mut errs: Vec<String> = (loose_lines(sh).iter())
        .map(|l| format!("scripts/check.sh: not all of a check: {l}"))
        .collect();
    let all: BTreeSet<String> = (std::fs::read_dir(root().join("tests")).expect("tests/"))
        .map(|f| f.expect("a test").file_name().into_string().unwrap())
        .filter_map(|f| f.strip_suffix(".rs").map(str::to_string))
        .collect();
    let (mut plain, mut under) = (BTreeSet::new(), BTreeSet::new());
    for g in check_groups(sh) {
        let at = sh.find(&format!("\n    {g})\n")).expect("a group");
        let body = sh[at..].split("\n      ;;\n").next().expect("its body");
        let body = command_lines(&body[g.len() + 7..]);
        if !body.iter().any(|l| !l.starts_with("say ")) {
            errs.push(format!("the group {g} runs nothing"));
        }
        for l in body.iter().filter(|_| check_list(sh, "CI").contains(&g)) {
            // A run of a few tests by name is none of the file.
            let Some(l) = l.strip_prefix("cargo test ") else {
                continue;
            };
            if l.contains(" -- ") {
                continue;
            }
            let ran = match l.contains("--features cipher") {
                true => &mut under,
                false => &mut plain,
            };
            for b in l.split("--test ").skip(1) {
                ran.extend(b.split(' ').next().map(str::to_string));
            }
            if let Some((_, but)) = l.split_once("$(targets_but") {
                let but = but.split(')').next().unwrap_or("");
                let but: BTreeSet<&str> = but.split(' ').chain(["source"]).collect();
                ran.extend(all.iter().filter(|t| !but.contains(t.as_str())).cloned());
            }
        }
    }
    for t in &all {
        let text = std::fs::read_to_string(root().join(format!("tests/{t}.rs"))).expect(t);
        let cipher = |l: &str| l.starts_with("#![cfg(") && l.contains("feature = \"cipher\"");
        let ran = match text.lines().any(cipher) {
            true => under.contains(t),
            false => plain.contains(t),
        };
        if ran == MAIN_ALONE.contains(&t.as_str()) {
            errs.push(format!(
                "tests/{t}.rs: run whole by the ci tier: {ran}, and in MAIN_ALONE: {ran}"
            ));
        }
    }
    errs
}

/// The tests of `files`, a path and its text each, that stand where nothing
/// runs them: in a directory of tests/, which no group names; a browser test
/// scripts/check.sh does not run; a fuzzer scripts/guided.sh does not; and one
/// ignored for a reason that says no other way it runs.
fn run_by_nothing(files: &BTreeMap<String, String>, check: &str, guided: &str) -> Vec<String> {
    let runs = command_lines(check);
    let mut out = Vec::new();
    for (path, text) in files {
        let mut parts = path.rsplit('/');
        let (name, dir) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
        let run = if path.starts_with("tests/") && name == "main.rs" {
            false
        } else if name.ends_with(".test.mjs") {
            let by = [format!("node {path}"), format!("node {path} ")];
            runs.iter().any(|l| *l == by[0] || l.starts_with(&by[1]))
        } else if path.starts_with("fuzz/") && dir == "targets" {
            check_list(guided, "TARGETS").contains(name.trim_end_matches(".rs"))
        } else {
            true
        };
        if !run {
            out.push(path.clone());
        }
        let lines: Vec<&str> = text.lines().map(str::trim).collect();
        for (i, l) in lines.iter().enumerate() {
            let maybe = l.starts_with("#[cfg_attr(") && l.contains("ignore");
            if !l.starts_with("#[ignore") && !maybe {
                continue;
            }
            let why = l.strip_prefix("#[ignore = \"").unwrap_or("");
            let test = lines[i..].iter().find_map(|l| l.strip_prefix("fn "));
            let test = test.and_then(|l| l.split('(').next()).unwrap_or("");
            // The parent, or the group, that runs it by name.
            let child = why
                .strip_prefix("the child of ")
                .and_then(|w| w.split('"').next());
            let run = ["a measurement: ", "writes "]
                .iter()
                .any(|w| why.starts_with(w))
                || child.is_some_and(|p| lines.contains(&&*format!("fn {p}() {{")))
                || why.contains("scripts/check.sh ") && check.contains(&format!(" {test} \\\n"))
                || why.contains("scripts/check.sh ") && check.contains(&format!(" {test}; do\n"));
            if !run {
                out.push(format!("{path}: {test}: {l}"));
            }
        }
    }
    out
}

/// What is wrong with the workflows, given as (name, text), over the texts of
/// scripts/check.sh and scripts/cost-red.sh.
fn ci_errors(files: &[(String, String)], sh: &str, red: &str) -> Vec<String> {
    let text = |n: &str| &files.iter().find(|(f, _)| *f == n).expect("a workflow").1;
    let mut errs = group_errors(sh);
    let known = check_groups(sh);
    let mut ran = BTreeSet::new();
    let mut requests = BTreeSet::new();
    let main_jobs = jobs_of(text("main.yml"));
    let called: BTreeSet<&str> = (main_jobs.values().flatten())
        .filter_map(|l| l.strip_prefix("    uses: ./.github/workflows/"))
        .collect();
    for (name, yaml) in files {
        let name = &name.as_str();
        let held = CI_HELD.contains(name);
        // A group a workflow run by hand names is one nothing runs.
        let runs = ["ci.yml", "main.yml"].contains(name) || called.contains(name);
        let lines = bare(yaml);
        for l in piped(yaml) {
            errs.push(format!("{name}: a step's exit is its pipe's: {l}"));
        }
        for l in &lines {
            let l = l.trim_start().trim_start_matches("- ");
            if l.starts_with("continue-on-error") {
                errs.push(format!("{name}: a failure ignored: {l}"));
            }
            if let Some(a) = l.strip_prefix("uses: ") {
                let sha = a.split('@').nth(1).and_then(|r| r.split(' ').next());
                let pinned =
                    sha.is_some_and(|s| s.len() == 40 && s.chars().all(|c| c.is_ascii_hexdigit()));
                if !pinned && !a.starts_with("./") {
                    errs.push(format!("{name}: an action not pinned to a commit: {a}"));
                }
            }
            // The step is the one command, whose exit is its verdict.
            let words = l.strip_prefix("run: sh scripts/check.sh ");
            let plain = words.is_some_and(|w| {
                w.chars()
                    .all(|c| c.is_ascii_alphanumeric() || " =$_-".contains(c))
            });
            if l.contains("scripts/check.sh") && !plain {
                errs.push(format!("{name}: check.sh's exit is not the step's: {l}"));
            }
            if *name == "ci.yml" && words.is_some_and(|w| !w.starts_with("ci ")) {
                errs.push(format!("{name}: a run outside the ci tier's limit: {l}"));
            }
            // A shell can throw an exit away, a leg left out runs nothing, a
            // ref is another tree than the event's, and a path or a branch
            // left out is a change nothing runs on.
            let own = [
                "shell:",
                "defaults:",
                "exclude:",
                "ref:",
                "paths:",
                "paths-ignore:",
                "branches-ignore:",
            ];
            if held && (own.iter().any(|w| l.starts_with(w))) {
                errs.push(format!("{name}: a check that may not run: {l}"));
            }
        }
        for (job, body) in jobs_of(yaml) {
            // A run of groups, and the matrix's where the run reads it.
            let step = |l: &&str| l.trim_start().trim_start_matches("- ").to_string();
            let steps: Vec<String> = body.iter().map(step).collect();
            let matrix = steps.contains(&"CHECK_GROUPS: ${{ matrix.groups }}".to_string());
            for l in steps.iter().filter(|_| runs) {
                let Some(run) = l.strip_prefix("run: sh scripts/check.sh ") else {
                    continue;
                };
                let of_matrix = (steps.iter())
                    .filter(|_| matrix && run.split(' ').any(|w| w == "$CHECK_GROUPS"))
                    .filter_map(|l| l.strip_prefix("groups: "));
                for g in std::iter::once(run)
                    .chain(of_matrix)
                    .flat_map(|l| l.split([' ', ',', '[', ']']))
                    .filter(|g| known.contains(*g))
                {
                    ran.insert(g.to_string());
                    if *name == "ci.yml" {
                        requests.insert(g.to_string());
                    }
                }
            }
            for l in body.iter().filter(|_| held) {
                let l = l.strip_prefix("      - ").or(l.strip_prefix("        "));
                if let Some(c) = l.and_then(|l| l.strip_prefix("if: ")) {
                    if c != "always()" {
                        errs.push(format!("{name}: {job}: a step runs only on {c}"));
                    }
                }
            }
            let calls = body.iter().any(|l| l.starts_with("    uses: "));
            let limit = body
                .iter()
                .find_map(|l| l.strip_prefix("    timeout-minutes: ")?.parse::<u32>().ok());
            // The tier's limit is scripts/tier.py's, and this a minute past it.
            let most = match (*name, job.as_str()) {
                // Twenty minutes of measuring, and ten for the two builds.
                ("ci.yml", "perf") => 31,
                ("ci.yml", _) => 21,
                // A sanitizer's leg, which is cut in two before this is raised.
                ("main.yml", "tsan" | "asan") => 75,
                ("main.yml", "loom") => 60,
                // A sweep on a machine of its own, which has no six hours' end.
                ("quiet-bench.yml", "full") => 4320,
                _ => 360,
            };
            if !calls && limit.is_none_or(|m| m > most) {
                errs.push(format!(
                    "{name}: {job}: a limit of {limit:?}, not {most} at most"
                ));
            }
            let cond = body.iter().find_map(|l| l.strip_prefix("    if: "));
            let verdict = (*name, job.as_str()) == ("ci.yml", "ci");
            // It runs where a part failed, and not where the run was cancelled.
            if verdict && cond != Some("${{ !cancelled() }}") {
                errs.push(format!("{name}: {job}: its verdict is given on {cond:?}"));
            }
            // quiet-bench.yml, by hand, asks which machine it was given, and
            // pr-caches.yml whose request it is.
            let asks = ["quiet-bench.yml", "pr-caches.yml"].contains(name);
            if cond.is_some() != verdict && !asks {
                errs.push(format!(
                    "{name}: {job}: a job's condition decides whether it runs: {cond:?}"
                ));
            }
        }
    }
    for g in &known {
        let said = CI_NOT_RUN.iter().any(|(n, _)| n == g);
        if ran.contains(g) == said {
            errs.push(format!(
                "the group {g}: run {}, said not to be {said}",
                ran.contains(g)
            ));
        }
    }
    if requests != check_list(sh, "CI") {
        errs.push(format!(
            "ci.yml runs {requests:?} for the ci tier, not check.sh's CI"
        ));
    }
    if !check_list(sh, "DEV").is_subset(&check_list(sh, "CI")) {
        errs.push("the ci tier does not hold all that dev does".into());
    }
    for want in [
        "\nUNIT_SECONDS=60\n",
        "tier ci 20 ",
        "\nDEV=\"unit unit-two perf=5m\"\n",
        " perf=20m\"\n",
        // The library's tests, on the build with a cipher too, less these.
        "\nUNIT_BUT=\"--skip db::quiet_litmus:: --skip db::room_order::\"\n",
        "\n  cargo test --profile checked --lib -- $UNIT_BUT $2\n",
        // In two parts, of one list: what the second names, and all else.
        &format!("\n      {UNIT_ONE}\n"),
        "\n      unit_tests unit-two \"$UNIT_TWO\"\n",
        "\n      cargo test --profile checked --features cipher --lib -- $UNIT_BUT\n",
    ] {
        if !sh.contains(want) {
            errs.push(format!("scripts/check.sh: no `{want}`"));
        }
    }
    // Every part of the ci tier is one the `ci` job waits for.
    let ci = jobs_of(text("ci.yml"));
    let parts: Vec<&str> = ci
        .keys()
        .map(String::as_str)
        .filter(|j| *j != "ci")
        .collect();
    let mut needs: Vec<&str> = ci
        .get("ci")
        .and_then(|b| {
            b.iter()
                .find_map(|l| l.strip_prefix("    needs: [")?.strip_suffix(']'))
        })
        .map(|l| l.split(", ").collect())
        .unwrap_or_default();
    needs.sort_unstable();
    if needs != parts {
        errs.push(format!("ci.yml: ci needs {needs:?} of {parts:?}"));
    }
    // Its verdict is every part's result, read.
    let steps = ci.get("ci").map(|b| {
        b.iter()
            .skip_while(|l| **l != "    steps:")
            .copied()
            .collect::<Vec<_>>()
    });
    let all = vec!["success"; parts.len()].join(" ");
    let want = format!(
        "    steps:
      - name: Every part passed
        env:
          RESULTS: ${{{{ join(needs.*.result, ' ') }}}}
        run: |
          echo \"$RESULTS\"
          [ \"$RESULTS\" = \"{all}\" ]"
    );
    if steps.unwrap_or_default() != want.lines().collect::<Vec<_>>() {
        errs.push("ci.yml: ci's step is not the one that reads every part's result".into());
    }
    for (name, on) in CI_ON {
        let head = bare(text(name));
        let block = head.iter().skip_while(|l| **l != "on:");
        let block: Vec<&str> = (block.take_while(|l| **l == "on:" || l.starts_with(' ')))
            .copied()
            .collect();
        if block != on.lines().collect::<Vec<_>>() {
            errs.push(format!("{name} runs on {block:?}, not on {on:?}"));
        }
    }
    for (name, job, line, why) in CI_LINES {
        let yaml = text(name);
        let head = || {
            bare(yaml)
                .into_iter()
                .take_while(|l| *l != "jobs:")
                .collect()
        };
        let body = match *job {
            "" => head(),
            j => jobs_of(yaml).remove(j).unwrap_or_default(),
        };
        if !body.contains(line) {
            errs.push(format!("{name}: {job}: no `{}`: {why}", line.trim()));
        }
        let env = line.trim_start().split_once(": ");
        let env = env.filter(|(k, _)| k.chars().all(|c| c.is_ascii_uppercase() || c == '_'));
        let Some((key, value)) = env else { continue };
        for file in CI_HELD {
            for l in bare(text(file)) {
                let set = l.trim_start().strip_prefix(key);
                if set.is_some_and(|v| v.starts_with(':') && v[1..].trim() != value) {
                    errs.push(format!("{file}: `{}`: {why}", l.trim()));
                }
            }
        }
    }
    for job in ["fuzz", "guided"] {
        let minutes = main_jobs.get(job).and_then(|b| {
            b.iter().find_map(|l| {
                l.strip_prefix("      minutes: '")?
                    .strip_suffix('\'')?
                    .parse()
                    .ok()
            })
        });
        if minutes.is_none_or(|m: u32| m == 0) {
            errs.push(format!("main.yml: {job} is given {minutes:?} minutes"));
        }
    }
    // The shares of the duets, first to last.
    let shards = main_jobs.get("perf").and_then(|b| {
        b.iter()
            .find_map(|l| l.strip_prefix("        shard: [")?.strip_suffix(']'))
    });
    let shards: Vec<&str> = shards.map(|l| l.split(", ").collect()).unwrap_or_default();
    let of = shards
        .first()
        .and_then(|s| s.split('/').nth(1)?.parse::<usize>().ok());
    let whole: Vec<String> = (1..=of.unwrap_or(0))
        .map(|i| format!("{i}/{}", of.unwrap_or(0)))
        .collect();
    if whole.is_empty() || shards != whole {
        errs.push(format!(
            "main.yml: perf: shares {shards:?} are not all of them"
        ));
    }
    // The sanitizers' legs. A leg of tsan's runs its red inputs, which take
    // minutes; asan's, a moment, every leg does.
    for (job, reds) in [("tsan", 1), ("asan", 0)] {
        let legs = main_jobs.get(job).and_then(|b| {
            b.iter()
                .find_map(|l| l.strip_prefix("        leg: [")?.strip_suffix(']'))
        });
        let legs: Vec<&str> = legs.map(|l| l.split(", ").collect()).unwrap_or_default();
        let of = |e| format!("main.yml: {job}: {e}");
        errs.extend(leg_errors(&legs, reds).into_iter().map(of));
    }
    // Each step of the count's red input is in one leg of cost.yml's, and in
    // the script's own list, which runs where no step is named.
    let steps = red_steps(red);
    let listed = check_list(red, "STEPS");
    if steps.is_empty() || listed != steps {
        errs.push(format!(
            "scripts/cost-red.sh: STEPS is {listed:?} of the steps {steps:?}"
        ));
    }
    let legs = jobs_of(text("cost.yml"))
        .remove("cost-red")
        .unwrap_or_default();
    let mut legs: Vec<&str> = (legs.iter())
        .filter_map(|l| l.strip_prefix("        steps: [")?.strip_suffix(']'))
        .flat_map(|l| l.split([',', ' ']))
        .filter(|s| !s.is_empty())
        .collect();
    legs.sort_unstable();
    if !legs.iter().eq(&steps) {
        errs.push(format!(
            "cost.yml: cost-red: its legs run {legs:?} of the steps {steps:?}"
        ));
    }
    // The cache main saves is the one a request looks for.
    let (saved, wanted) = (
        cache_key(text("main.yml"), "caches"),
        cache_key(text("ci.yml"), "suite"),
    );
    if saved.is_empty() || saved != wanted {
        errs.push(format!(
            "main.yml saves the suite's cache under another key than ci.yml's: {saved:?} for {wanted:?}"
        ));
    }
    if !text("main.yml").contains("\n  push:\n    branches: [main]\n") {
        errs.push("main.yml does not run on a merge to main".into());
    }
    if bare(text("prune.yml")) != PRUNE.lines().collect::<Vec<_>>() {
        errs.push("prune.yml, which deletes branches, is not the text held here".into());
    }
    errs
}

/// What the coverage-guided fuzzers start from (fuzz/corpus) is small and
/// there, with a red input, for every target scripts/guided.sh names; and the
/// build of theirs in which every checksum matches is one nothing but that
/// script and the lint of it asks for.
#[test]
fn the_guided_fuzzers_corpus_is_small_and_their_build_their_own() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let sh = std::fs::read_to_string(root.join("scripts/guided.sh")).unwrap();
    let targets = sh
        .lines()
        .find_map(|l| l.strip_prefix("TARGETS=\""))
        .unwrap();
    let mut bytes = 0;
    let mut named = 0;
    for t in targets.trim_end_matches('"').split(' ') {
        named += 1;
        let files: Vec<u64> = std::fs::read_dir(root.join("fuzz/corpus").join(t))
            .unwrap_or_else(|e| panic!("fuzz/corpus/{t}: {e}"))
            .map(|f| f.unwrap().metadata().unwrap().len())
            .collect();
        assert!(!files.is_empty(), "fuzz/corpus/{t} is empty");
        bytes += files.iter().sum::<u64>();
        assert!(root.join("fuzz/red").join(t).is_file(), "fuzz/red/{t}");
        assert!(root.join(format!("fuzz/targets/{t}.rs")).is_file(), "{t}");
    }
    assert!(named >= 3, "{targets}");
    assert!(bytes < 1_000_000, "fuzz/corpus holds {bytes} bytes");
    // Every file a build is configured in, whatever the spelling: the two
    // manifests name the word to the lint of unknown ones, and the module's
    // red input is told of the build by what it reads.
    let out = std::process::Command::new("git")
        .args(["grep", "-l", "supdb_guided", "--"])
        .args(["*.toml", "*.sh", "*.yml", "*.mjs", "*build.rs", ":!src"])
        .current_dir(root)
        .output()
        .unwrap();
    let asks = String::from_utf8(out.stdout).unwrap();
    assert_eq!(
        asks,
        "Cargo.toml\nfuzz/Cargo.toml\nscripts/check.sh\nscripts/guided.sh\nweb/forged.test.mjs\n"
    );
}

#[test]
fn every_test_stands_where_something_runs_it() {
    // A file not yet added is one too.
    let out = std::process::Command::new("git")
        .args([
            "ls-files",
            "-co",
            "--exclude-standard",
            "--",
            "*.rs",
            "*.mjs",
        ])
        .current_dir(root())
        .output()
        .unwrap();
    let mut files = BTreeMap::new();
    for p in String::from_utf8(out.stdout).unwrap().lines() {
        // One taken out and not yet committed is none.
        if let Ok(text) = std::fs::read_to_string(root().join(p)) {
            files.insert(p.to_string(), text);
        }
    }
    let script = |n: &str| std::fs::read_to_string(root().join("scripts").join(n)).unwrap();
    let (check, guided) = (script("check.sh"), script("guided.sh"));
    let of = |files: &BTreeMap<String, String>| run_by_nothing(files, &check, &guided);
    assert_eq!(of(&files), Vec::<String>::new());
    for (path, text) in [
        ("tests/fresh/main.rs", ""),
        ("web/fresh.test.mjs", ""),
        ("fuzz/targets/fresh.rs", ""),
        ("tests/a.rs", "#[ignore]\nfn t() {"),
        ("tests/a.rs", "#[ignore = \"flaky\"]\nfn t() {"),
        ("src/a.rs", "    #[cfg_attr(unix, ignore)]\n    fn t() {"),
        ("tests/a.rs", "#[ignore = \"the child of gone\"]\nfn t() {"),
        (
            "tests/a.rs",
            "#[ignore = \"needs it: scripts/check.sh fscrypt\"]\nfn t() {",
        ),
    ] {
        let one = BTreeMap::from([(path.to_string(), text.to_string())]);
        assert_eq!(of(&one).len(), 1, "{path}: {text}");
    }
    let dir = files.keys().filter(|p| p.ends_with(".test.mjs"));
    assert!(dir.count() >= 6, "the browser's tests are read");
}

#[test]
fn a_steps_exit_lost_to_a_pipe_is_seen() {
    let of = |run: &str| piped(&format!("jobs:\n  a:\n    steps:\n      - run: {run}\n"));
    for lost in [
        "a | tee b",
        "a|tee b",
        "|\n          set -eu\n          a > b\n          c 'd|e' | tee f",
        "|\n          x=\"$(a | b)\"",
        "|\n          a |\n            b\n      - run: |\n          set -o pipefail",
    ] {
        assert_eq!(of(lost).len(), 1, "{lost}");
    }
    for kept in [
        "a || b",
        "a 'b | c'",
        "|\n          a\n          # b | c",
        "|\n          set -euo pipefail\n          a | b",
        "|\n          case \"$a\" in b|c) d ;; esac",
    ] {
        assert_eq!(of(kept), Vec::<String>::new(), "{kept}");
    }
}

/// The workflows, scripts/check.sh and scripts/cost-red.sh.
fn ci_as_it_stands() -> (Vec<(String, String)>, String, String) {
    let dir = std::fs::read_dir(root().join(".github/workflows")).expect("the workflows");
    let mut files: Vec<(String, String)> = dir
        .map(|f| f.expect("a workflow").file_name().into_string().unwrap())
        .map(|f| (f.clone(), workflow(&f)))
        .collect();
    files.sort();
    let script = |n: &str| {
        std::fs::read_to_string(root().join("scripts").join(n))
            .unwrap_or_else(|e| panic!("{n}: {e}"))
    };
    (files, script("check.sh"), script("cost-red.sh"))
}

#[test]
fn every_check_runs_in_ci_and_a_red_one_stops_a_merge() {
    let (files, sh, red) = ci_as_it_stands();
    let errs = ci_errors(&files, &sh, &red);
    assert!(errs.is_empty(), "{}", errs.join("\n"));
    let suite = std::fs::read_to_string(root().join("bench/scripts/check.sh")).unwrap();
    assert_eq!(loose_lines(&suite), Vec::<String>::new());
    assert!(!loose_lines(&suite.replace(" -- -D warnings", "")).is_empty());
}

#[test]
fn a_check_that_stops_running_in_ci_is_seen() {
    let (files, sh, red) = ci_as_it_stands();
    for (file, from, to, want) in [
        (
            "main.yml",
            "run: sh scripts/check.sh loom",
            "run: true",
            "the group loom",
        ),
        ("ci.yml", "test-sync, ", "", "for the ci tier"),
        ("ci.yml", "test-power, ", "", "for the ci tier"),
        (
            "ci.yml",
            "check.sh ci perf",
            "check.sh ci",
            "for the ci tier",
        ),
        ("ci.yml", "    timeout-minutes: 21\n", "", "engine: a limit"),
        (
            "ci.yml",
            "needs: [engine, suite, lists, perf]",
            "needs: [engine]",
            "ci needs",
        ),
        (
            "ci.yml",
            "!cancelled()",
            "always()",
            "ci: its verdict is given on",
        ),
        (
            "ci.yml",
            "    if: ${{ !cancelled() }}\n",
            "",
            "ci: a job's condition",
        ),
        (
            "ci.yml",
            "  lists:\n",
            "  lists:\n    if: false\n",
            "lists: a job's condition",
        ),
        (
            "ci.yml",
            "  lists:\n",
            "  lists:\n    continue-on-error: true\n",
            "ignored",
        ),
        ("ci.yml", "\n  pull_request:\n", "\n", "ci.yml runs on"),
        (
            "ci.yml",
            "@3d3c42e5aac5ba805825da76410c181273ba90b1",
            "@v7",
            "not pinned",
        ),
        ("main.yml", "    branches: [main]\n", "", "a merge to main"),
        (
            "ci.yml",
            "        run: sh bench/scripts/v0.sh\n",
            "        run: true\n",
            "another key",
        ),
        (
            "main.yml",
            "          shared-key: suite\n",
            "",
            "another key",
        ),
        ("prune.yml", "default: false", "default: true", "prune.yml"),
        (
            "ci.yml",
            "          [ \"$RESULTS\" = \"success success success success\" ]",
            "          true",
            "reads every part's result",
        ),
        (
            "ci.yml",
            "check.sh ci lists",
            "check.sh ci lists || true",
            "is not the step's",
        ),
        (
            "ci.yml",
            "check.sh ci perf",
            "check.sh ci perf || true",
            "is not the step's",
        ),
        (
            "main.yml",
            "check.sh loom",
            "check.sh loom || true",
            "is not the step's",
        ),
        (
            "ci.yml",
            "      - name: The engine against its base\n",
            "      - name: The engine against its base\n        if: false\n",
            "perf: a step runs only on",
        ),
        (
            "ci.yml",
            "      - name: The groups\n",
            "      - if: github.ref == 'refs/heads/main'\n        name: The groups\n",
            "engine: a step runs only on",
        ),
        (
            "ci.yml",
            "        run: sh scripts/check.sh ci $CHECK_GROUPS",
            "        run: true",
            "for the ci tier",
        ),
        ("ci.yml", "check.sh ci lists", "check.sh lists", "limit"),
        (
            "main.yml",
            "    uses: ./.github/workflows/cost.yml",
            "    uses: ./.github/workflows/fuzz.yml",
            "the group cost-count",
        ),
        (
            "cost.yml",
            "run: sh scripts/check.sh cost-count",
            "run: true",
            "the group cost-count",
        ),
        (
            "cost.yml",
            "run: sh scripts/check.sh cost-red",
            "run: true",
            "the group cost-red",
        ),
        (
            "cost.yml",
            "check.sh cost-red",
            "check.sh cost-red || true",
            "is not the step's",
        ),
        (
            "cost.yml",
            "run: sh scripts/check.sh cost-count",
            "run: sh scripts/check.sh cost",
            "the group cost: run true",
        ),
        // A leg of the red input's steps, a step of one, a step the script
        // has not, and one in two legs.
        ("cost.yml", ", K T", "", "its legs run"),
        ("cost.yml", "W U", "W", "its legs run"),
        ("cost.yml", "C Q H]", "C Q H Z]", "its legs run"),
        ("cost.yml", "C Q H]", "C Q H A]", "its legs run"),
        (
            "cost.yml",
            "COST_RED_STEPS: ${{ matrix.steps }}",
            "COST_RED_STEPS: A",
            "leave the others unrun",
        ),
        (
            "main.yml",
            "    uses: ./.github/workflows/fuzz.yml",
            "    uses: ./.github/workflows/cost.yml",
            "the group fuzz",
        ),
        ("main.yml", "2/12, 3/12, ", "", "are not all of them"),
        (
            "main.yml",
            "shard: [1/12, 2/12, 3/12, 4/12, 5/12, 6/12, 7/12, 8/12, 9/12, 10/12, 11/12, 12/12]",
            "shard: [1/12]",
            "are not all of them",
        ),
        // A sanitizer's leg: a part of a binary dropped, one run twice, one
        // of no such name, one no leg runs; the leg of the rest gone or
        // short; the red inputs in no leg and in two; a job of one leg.
        (
            "main.yml",
            "db 2/2 cipher",
            "cipher",
            "tsan: db: the parts {\"1/2\"} are not",
        ),
        ("main.yml", "red db 1/2 durable", "red db 1/2 durable lib", "tsan: lib 1/1 is in two legs"),
        (
            "main.yml",
            "cipher lib, but cipher",
            "ciphers lib, but ciphers",
            "tsan: ciphers is no test binary",
        ),
        ("main.yml", "db 2/2 cipher lib", "db 2/2 cipher", "tsan: the legs of every other"),
        (
            "main.yml",
            ", but cipher db durable lib]",
            "]",
            "tsan: the legs of every other binary leave out []",
        ),
        (
            "main.yml",
            "but cipher db durable lib",
            "but cipher db durable fences lib",
            "tsan: the legs of every other",
        ),
        ("main.yml", "red db 1/2", "db 1/2", "0 legs run the red inputs"),
        ("main.yml", "db 2/2", "red db 2/2", "2 legs run the red inputs"),
        ("main.yml", "[db durable, but db durable]", "[db durable, but db]", "asan: the legs of"),
        ("main.yml", "[db durable, but db durable]", "[db durable]", "asan: the legs of"),
        (
            "main.yml",
            "SAN_LEG: ${{ matrix.leg }}",
            "SAN_LEG: links",
            "leaves the others unrun",
        ),
        (
            "main.yml",
            "        env:\n          SAN_LEG: ${{ matrix.leg }}\n        run: sh scripts/check.sh asan",
            "        run: sh scripts/check.sh asan",
            "as the tsan job's",
        ),
        ("main.yml", ", macos-latest]", "]", "a platform's tests"),
        (
            "main.yml",
            ", macos-latest]\n    runs-on",
            "]\n    runs-on",
            "the suite's tests",
        ),
        (
            "main.yml",
            ", macos-latest]\n    runs-on: ${{ matrix.runner }}",
            ", macos-latest]\n    runs-on: ubuntu-24.04",
            "the suite's platforms",
        ),
        (
            "main.yml",
            "run: sh scripts/check.sh bench\n",
            "run: true\n",
            "the group bench",
        ),
        ("main.yml", ", stride ships", "", "the group stride"),
        ("main.yml", "onefile lint]", "onefile]", "these groups run"),
        (
            "main.yml",
            "CHECK_GROUPS: ${{ matrix.groups }}",
            "CHECK_GROUPS: build test",
            "the group onefile",
        ),
        (
            "main.yml",
            "        runner: [ubuntu-24.04, ubuntu-24.04-arm]",
            "        runner: [ubuntu-24.04]",
            "each architecture",
        ),
        (
            "main.yml",
            "        runner: [ubuntu-24.04, ubuntu-24.04-arm, macos-latest]\n",
            "        runner: [ubuntu-24.04, ubuntu-24.04-arm, macos-latest]\n        exclude:\n",
            "may not run",
        ),
        (
            "main-green.yml",
            "  pull_request:\n    types: [opened, reopened, synchronize, labeled, unlabeled]\n",
            "",
            "main-green.yml runs on",
        ),
        (
            "main-green.yml",
            "    workflows: [main]\n",
            "    workflows: [ci]\n",
            "main-green.yml runs on",
        ),
        (
            "ci.yml",
            "  pull_request:\n",
            "  pull_request:\n    branches: [main]\n",
            "ci.yml runs on",
        ),
        (
            "ci.yml",
            "  pull_request:\n",
            "  pull_request:\n    paths-ignore: ['**.md']\n",
            "ci.yml runs on",
        ),
        ("ci.yml", ", edited]", "]", "ci.yml runs on"),
        (
            "fuzz.yml",
            "github.run_id",
            "github.run_number",
            "its seeds repeat",
        ),
        (
            "main.yml",
            "format('against {0}'",
            "format('at {0}'",
            "another base by it",
        ),
        (
            "cover.yml",
            "    timeout-minutes: 150\n",
            "",
            "cover: a limit",
        ),
        (
            "kernel.yml",
            "@3d3c42e5aac5ba805825da76410c181273ba90b1",
            "@v7",
            "not pinned",
        ),
        (
            "main.yml",
            "    steps:\n",
            "    defaults:\n      run:\n        shell: bash -c true {0}\n    steps:\n",
            "may not run",
        ),
        (
            "main-green.yml",
            "run: sh scripts/main-green.sh post",
            "run: true",
            "what a merge waits for",
        ),
        (
            "main-green.yml",
            "main-green.sh post",
            "main-green.sh post || true",
            "what a merge waits for",
        ),
        (
            "ci.yml",
            "${{ github.event.pull_request.base.sha }}\n        run: sh scripts/check.sh ci lists",
            "${{ github.sha }}\n        run: sh scripts/check.sh ci lists",
            "raises nothing",
        ),
        (
            "ci.yml",
            "${{ github.event.pull_request.base.sha }}\n          GH_TOKEN",
            "${{ github.event.pull_request.head.sha }}\n          GH_TOKEN",
            "no slower",
        ),
        (
            "ci.yml",
            "          persist-credentials: false\n",
            "          persist-credentials: false\n          ref: main\n",
            "may not run",
        ),
        (
            "main.yml",
            "INPUT_BASE: ${{ inputs.base }}",
            "INPUT_BASE: ${{ github.sha }}",
            "hides the last green run",
        ),
        (
            "cost.yml",
            "INPUT_BASE: ${{ inputs.base }}",
            "INPUT_BASE: ${{ github.sha }}",
            "as perf's",
        ),
        (
            "main.yml",
            "PERF_SHARD: ${{ matrix.shard }}",
            "PERF_SHARD: 1/12",
            "leaves the rest",
        ),
        (
            "main.yml",
            "    branches: [main]\n",
            "    branches: [main]\n    paths-ignore: ['**.md']\n",
            "may not run",
        ),
        (
            "main.yml",
            "cancel-in-progress: false",
            "cancel-in-progress: true",
            "the one before it",
        ),
        (
            "fuzz.yml",
            "        set: ${{ fromJSON(needs.sets.outputs.sets) }}",
            "        set: [plain]",
            "as the line above",
        ),
        ("main.yml", "minutes: '30'", "minutes: '0'", "0) minutes"),
        (
            "ci.yml",
            "          CHECK_GROUPS: ${{ matrix.groups }}\n",
            "          CHECK_GROUPS: ${{ matrix.groups }}\n          SUPDB_PR_BASE: ${{ github.sha }}\n",
            "ci.yml: `SUPDB_PR_BASE: ${{ github.sha }}`",
        ),
    ] {
        let mut broken = files.clone();
        let t = &mut broken.iter_mut().find(|(f, _)| *f == file).expect(file).1;
        assert!(t.contains(from), "{file} has no {from:?}");
        *t = t.replacen(from, to, 1);
        let errs = ci_errors(&broken, &sh, &red);
        assert!(errs.iter().any(|e| e.contains(want)), "{want}: {errs:?}");
    }
    for (job, limit) in [("tsan", 75), ("asan", 75), ("loom", 60)] {
        let mut broken = files.clone();
        let main = broken.iter_mut().find(|(f, _)| f == "main.yml");
        let t = &mut main.expect("main.yml").1;
        let at = t.find(&format!("\n  {job}:\n")).expect(job);
        let more = t[at..].replacen(
            &format!("    timeout-minutes: {limit}\n"),
            &format!("    timeout-minutes: {}\n", limit + 1),
            1,
        );
        t.replace_range(at.., &more);
        let errs = ci_errors(&broken, &sh, &red);
        let want = format!("main.yml: {job}: a limit of Some({}), not", limit + 1);
        assert!(errs.iter().any(|e| e.contains(&want)), "{want}: {errs:?}");
    }
    let apart = sh.replacen("CI=\"unit ", "CI=\"", 1);
    let errs = ci_errors(&files, &apart, &red);
    assert!(
        errs.iter().any(|e| e.contains("all that dev does")),
        "{errs:?}"
    );
    for (from, to) in [
        (" --features cipher --lib -- $UNIT_BUT\n", " --version\n"),
        (
            "cipher --lib -- $UNIT_BUT\n",
            "cipher --lib -- $UNIT_BUT || true\n",
        ),
        ("--skip db::quiet_litmus::", "--skip db::"),
        ("--lib -- $UNIT_BUT $2\n", "--lib -- $UNIT_BUT $2 || true\n"),
        ("' --skip %s' $UNIT_TWO", "' --skip %s' $UNIT_TWO db::"),
        ("unit-two \"$UNIT_TWO\"", "unit-two db::zfile::"),
        ("CI=\"unit unit-two ", "CI=\"unit "),
    ] {
        assert!(sh.contains(from), "check.sh has no {from:?}");
        let errs = ci_errors(&files, &sh.replacen(from, to, 1), &red);
        assert!(!errs.is_empty(), "{to:?}");
    }
    // A group that checks less than it says.
    for (from, to, want) in [
        (
            "--no-fail-fast\n      fuzz",
            "--no-fail-fast || true\n      fuzz",
            "not all of",
        ),
        ("signed.sh || exit 1", "signed.sh || :", "not all of"),
        (
            "--test power\n",
            "--test power -- --skip a_cut\n",
            "not all of",
        ),
        (
            "--release --lib -- -D warnings",
            "--release --lib",
            "not all of",
        ),
        (
            "clippy --locked --release --lib",
            "clippy --release --lib",
            "not all of",
        ),
        ("RUSTDOCFLAGS=\"-D warnings\" cargo", "cargo", "not all of"),
        (
            "\"test-fuzz\"\n      fuzz_ranges\n",
            "\"test-fuzz\"\n",
            "test-fuzz runs nothing",
        ),
        (
            "power durable db)",
            "power durable db zpages)",
            "tests/zpages.rs",
        ),
        (
            "--test durable --test db\n",
            "--test durable\n",
            "tests/db.rs",
        ),
        ("--test cipher --test", "--test", "tests/cipher.rs"),
        (
            "--test cipher --test",
            "--test keydump --test cipher --test",
            "tests/keydump.rs",
        ),
        (
            "--test power\n",
            "--test power a_cut -- --exact\n",
            "tests/power.rs",
        ),
    ] {
        assert!(sh.contains(from), "check.sh has no {from:?}");
        let errs = group_errors(&sh.replacen(from, to, 1));
        assert!(errs.iter().any(|e| e.contains(want)), "{want}: {errs:?}");
    }
    let longer = sh.replacen("tier ci 20 ", "tier ci 30 ", 1);
    assert!(
        !ci_errors(&files, &longer, &red).is_empty(),
        "a longer tier"
    );
    // A step the script gains and no leg names, and one it runs nowhere.
    for (from, to, want) in [
        (
            "\nstep_G() {\n",
            "\nstep_Z() {\n:\n}\n\nstep_G() {\n",
            "its legs run",
        ),
        ("\nSTEPS=\"A G ", "\nSTEPS=\"A ", "STEPS is"),
    ] {
        assert!(red.contains(from), "cost-red.sh has no {from:?}");
        let errs = ci_errors(&files, &sh, &red.replacen(from, to, 1));
        assert!(errs.iter().any(|e| e.contains(want)), "{want}: {errs:?}");
    }
}

/// The commands of one line of shell as words, a quoted word one word and a
/// substitution's command one of its own.
fn commands(line: &str) -> Vec<Vec<String>> {
    // An open command: its words, the one being read, whether that is in
    // double quotes, and what closes the substitution it is in.
    type Open = (Vec<String>, Option<String>, bool, char);
    let mut open: Vec<Open> = vec![(Vec::new(), None, false, '\0')];
    let mut done = Vec::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        let (words, word, double, close) = open.last_mut().expect("the line's own");
        match c {
            '\\' => word.get_or_insert_default().extend(chars.next()),
            '\'' if !*double => {
                let word = word.get_or_insert_default();
                word.extend(chars.by_ref().take_while(|c| *c != '\''));
            }
            '"' => {
                *double = !*double;
                word.get_or_insert_default();
            }
            _ if c == *close && !*double => {
                words.extend(word.take());
                done.extend(open.pop().map(|o| o.0));
            }
            '`' => open.push((Vec::new(), None, false, '`')),
            '$' if chars.peek() == Some(&'(') => {
                chars.next();
                word.get_or_insert_default().push('$');
                open.push((Vec::new(), None, false, ')'));
            }
            ' ' | '\t' if !*double => words.extend(word.take()),
            ';' | '|' | '&' | '(' | ')' if !*double => {
                words.extend(word.take());
                done.push(std::mem::take(words));
            }
            _ => word.get_or_insert_default().push(c),
        }
    }
    done.extend(open.into_iter().map(|(mut words, word, ..)| {
        words.extend(word);
        words
    }));
    done
}

/// Whether a command takes a flag GNU's tool has and the one macOS ships has
/// not: `sed -i` with no suffix joined to it, `grep -P`, `date -d`, `stat
/// -c`, `readlink -f`, `-e` and `-m`, `head` told to leave out the last
/// lines or bytes, and the long name of each.
fn takes_gnu_only(words: &[String]) -> bool {
    // A tool, its flags here, those that take a value, and the long names.
    const TOOLS: [(&str, &str, &str, &[&str]); 6] = [
        ("sed", "i", "efl", &["--in-place"]),
        ("grep", "P", "efmABCdD", &["--perl-regexp"]),
        ("date", "d", "frsv", &["--date"]),
        ("stat", "c", "ft", &["--format", "--printf"]),
        ("readlink", "fem", "", &["--canonicalize"]),
        ("head", "", "nc", &["--lines=-", "--bytes=-"]),
    ];
    words.iter().enumerate().any(|(i, w)| {
        let name = w.rsplit('/').next().unwrap_or(w);
        let Some((tool, gnu, valued, long)) = TOOLS.iter().find(|t| t.0 == name) else {
            return false;
        };
        let mut args = words[i + 1..].iter().take_while(|w| *w != "--");
        while let Some(arg) = args.next() {
            if long.iter().any(|l| arg.starts_with(l)) {
                return true;
            }
            let Some(flags) = arg.strip_prefix('-').filter(|f| !f.starts_with('-')) else {
                continue;
            };
            for (at, f) in flags.char_indices() {
                let joined = &flags[at + f.len_utf8()..];
                if gnu.contains(f) && (*tool != "sed" || joined.is_empty()) {
                    return true;
                }
                // What follows is its value, a suffix for `sed -i.bak`.
                if valued.contains(f) || gnu.contains(f) {
                    // GNU's `stat -f` takes none.
                    let apart = joined.is_empty() && *tool != "stat";
                    let next = if apart { args.next() } else { None };
                    let value = next.map_or(joined, |v| v);
                    if *tool == "head" && value.starts_with('-') {
                        return true;
                    }
                    break;
                }
            }
        }
        false
    })
}

/// The lines of a shell script with such a command, one carried on by a
/// backslash read as one.
fn gnu_only(sh: &str) -> Vec<String> {
    sh.replace("\\\n", " ")
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#'))
        .filter(|l| commands(l).iter().any(|c| takes_gnu_only(c)))
        .map(str::to_string)
        .collect()
}

/// main runs the scripts on macOS too, where a request does not.
#[test]
fn no_script_takes_a_flag_only_gnus_tools_have() {
    for gnu in [
        "sed -i 's/a/b/' f",
        "sed -E -i s/a/b/ f",
        "x=$(grep -oP 'a' f)",
        "a | /usr/bin/grep -qP b",
        "date -u -d @0 +%s",
        "stat -c %s f",
        "[ -n \"$(readlink -f f)\" ]",
        "head -n -1 f",
        "head -n-1 f",
        "head -qc -1 f",
        "head --lines=-1 f",
        "head --bytes=-1 f",
        "sed --in-place s/a/b/ f",
        "sed -e s/a/b/ -i f",
        "sed 's/a b/c/' f -ni",
        "grep --perl-regexp a f",
        "grep -A 2 -P a f",
        "grep -A2 -P a f",
        "date --date=@0",
        "date -d@0",
        "date +%s -d @0",
        "stat -c%s f",
        "stat --format=%s f",
        "stat --printf=%s f",
        "stat f -c %s",
        "stat -f -c %T f",
        "readlink -e f",
        "readlink -nm f",
        "readlink --canonicalize f",
        "x=`stat -c %s f`",
        "echo \"a $(date -d \"$x\") b\"",
    ] {
        assert_eq!(gnu_only(gnu), [gnu]);
    }
    for both in [
        "sed -i.bak s/a/b/ f",
        "sed -n 's/ -i //p' f",
        "grep -E -- -P f",
        "date -u +%d",
        "head -n 1 f",
        "# sed -i s/a/b/ f",
        "readlink f",
        "sed -i.bak -e s/a/b/ f",
        "sed -e -i f",
        "grep -e -P f",
        "grep -eP f",
        "echo \"a; date -d b\"",
        "date +%s; tar -d f",
        "stat -f%c f",
        "stat f | cut -c 1",
        "date \"$(basename -d)\"",
        "date +%s\\ -d",
    ] {
        assert_eq!(gnu_only(both), Vec::<String>::new(), "{both}");
    }
    assert_eq!(gnu_only("stat \\\n  -c %s f\n").len(), 1);
    let mut read = 0;
    for dir in ["scripts", "bench/scripts"] {
        for f in std::fs::read_dir(root().join(dir)).expect("the scripts") {
            let p = f.expect("a script").path();
            if p.extension().is_some_and(|e| e == "sh") {
                let sh = std::fs::read_to_string(&p).expect("a script reads");
                assert_eq!(gnu_only(&sh), Vec::<String>::new(), "{}", p.display());
                read += 1;
            }
        }
    }
    assert!(read > 30, "{read} scripts read");
}

/// `scripts/check.sh dev` ends in the duet, which only Linux on x86-64 can
/// measure: elsewhere a change that leaves the engine as its base has it is
/// green still, and one of the engine's is refused.
#[test]
fn a_duet_of_an_engine_that_did_not_move_is_green_on_any_machine() {
    let at = common::scratch("duet");
    let write = |p: &str, text: &str| {
        let p = at.join(p);
        std::fs::create_dir_all(p.parent().expect("a directory")).expect("made");
        std::fs::write(p, text).expect("written");
    };
    let duet = std::fs::read_to_string(root().join("bench/scripts/duet.sh")).expect("the duet");
    write("tree/bench/scripts/duet.sh", &duet);
    write("tree/src/lib.rs", "");
    write("tree/README.md", "");
    write("bin/uname", "#!/bin/sh\necho Darwin arm64\n");
    let run = |line: &str| {
        let sh = format!("chmod +x bin/uname && PATH=\"$PWD/bin:$PATH\" && cd tree && {line}");
        let out = std::process::Command::new("sh")
            .args(["-c", &sh])
            .current_dir(&at)
            .output()
            .expect("a shell");
        let said = [out.stdout, out.stderr].concat();
        (
            out.status.code(),
            String::from_utf8_lossy(&said).into_owned(),
        )
    };
    let made = run("git init -q && git add -A && \
         git -c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -qm base");
    assert_eq!(made.0, Some(0), "{}", made.1);
    let duet = "PERF_BASE=HEAD sh bench/scripts/duet.sh 5";
    write("tree/README.md", "a word\n");
    let (code, said) = run(duet);
    assert_eq!(code, Some(0), "{said}");
    assert!(said.contains("there is nothing to measure"), "{said}");
    for engine in ["tree/src/lib.rs", "tree/src/new.rs"] {
        write(engine, "// moved\n");
        let (code, said) = run(duet);
        assert_eq!(code, Some(2), "{said}");
        let last = said.trim_end().lines().last().unwrap_or_default();
        assert!(last.contains("perf runs on Linux on x86-64"), "{said}");
        write("tree/src/lib.rs", "");
    }
    std::fs::remove_dir_all(&at).expect("removed");
}

/// The lines of a script whose verdict names a log on the machine and that
/// print nothing of it: none on the line or the two before it calls
/// scripts/said.py. A red input that passed has nothing to say.
fn logs_not_said(text: &str) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    let names = |l: &str| {
        let said = ["fail \"", "echo \"", "failed: "]
            .iter()
            .any(|v| l.contains(v));
        let log = ["log)\"", ".log\"", ".vg\"", ".err\" >&2", "log\")"];
        said && log.iter().any(|end| l.contains(end))
            && ["see $", "($", "; $"].iter().any(|at| l.contains(at))
            && !l.contains("passed over its mutant")
    };
    let says = |l: &&str| {
        let l = l.trim_start();
        !l.starts_with('#')
            && ["said.py\"", "said.py ", "show \"$", "said \"$"]
                .iter()
                .any(|c| l.contains(c))
    };
    (0..lines.len())
        .filter(|&i| !lines[i].trim_start().starts_with('#') && names(lines[i]))
        .filter(|&i| {
            !lines[i.saturating_sub(2)..(i + 3).min(lines.len())]
                .iter()
                .any(says)
        })
        .map(|i| format!("{}: {}", i + 1, lines[i].trim()))
        .collect()
}

/// A hosted machine's files go with it: a script whose verdict names a log
/// prints what the log says of the failure.
#[test]
fn a_verdict_that_names_a_log_prints_what_it_says() {
    let (mut errs, mut callers) = (Vec::new(), 0);
    for dir in ["scripts", "bench/scripts"] {
        for f in std::fs::read_dir(root().join(dir)).expect("a directory") {
            let f = f.expect("an entry").path();
            if f.extension().is_none_or(|e| e != "sh") {
                continue;
            }
            let text = std::fs::read_to_string(&f).expect("a script");
            callers += usize::from(text.contains("said.py"));
            errs.extend(
                logs_not_said(&text)
                    .iter()
                    .map(|e| format!("{}:{e}", f.display())),
            );
        }
    }
    assert!(
        errs.is_empty(),
        "a log named and not printed:\n{}",
        errs.join("\n")
    );
    assert!(callers >= 8, "{callers} scripts call scripts/said.py");
    for lost in [
        "a || fail \"it failed ($log)\"",
        "a || fail \"it failed ($res; $log)\"",
        "echo \"cost: it failed; see $W/out/a.vg\"",
        "# show \"$log\"\nfail \"it failed ($log)\"",
    ] {
        assert_eq!(logs_not_said(lost).len(), 1, "{lost}");
    }
    for said in [
        "show \"$log\"\nfail \"it failed ($log)\"",
        "# fail \"it failed ($log)\"",
        "fail \"it failed ($res)\"",
    ] {
        assert!(logs_not_said(said).is_empty(), "{said}");
    }
}

/// Each model of the loom group's is in its script's list and has a red input
/// there: a model the list does not name ends the group, which runs on `main`
/// alone.
#[test]
fn the_loom_groups_list_names_every_model() {
    let models_in = |file: &str, from: &str, module: &str| -> Vec<String> {
        let text = std::fs::read_to_string(root().join(file)).expect("read");
        let at = text.find(from).unwrap_or_else(|| panic!("{file}: {from}"));
        let lines: Vec<&str> = text[at..].lines().map(str::trim).collect();
        // The attributes between the test's own and its function are passed.
        let tests = lines.iter().enumerate().filter(|(_, l)| **l == "#[test]");
        let name = |i: usize| lines[i..].iter().find_map(|l| l.strip_prefix("fn "));
        let named = tests.map(|(i, _)| name(i).expect("a function"));
        named
            .map(|l| format!("{module}::{}", l.split('(').next().expect("a name")))
            .collect()
    };
    let mut models = models_in("src/db/loom_models.rs", "", "db::loom_models");
    let mut of_pager = models_in(
        "src/db/pager.rs",
        "mod loom_models {",
        "db::pager::loom_models",
    );
    // The module's own: what follows it in the file is a test of another's.
    let pager = std::fs::read_to_string(root().join("src/db/pager.rs")).expect("read");
    let at = pager.find("mod loom_models {").expect("the module");
    let body = &pager[at..at + pager[at..].find("\n}\n").expect("its end")];
    of_pager.retain(|m| body.contains(&format!("fn {}(", m.rsplit("::").next().expect("a name"))));
    assert!(models.len() > 10 && of_pager.len() == 2, "{of_pager:?}");
    models.append(&mut of_pager);
    models.sort();
    let script = std::fs::read_to_string(root().join("scripts/loom.sh")).expect("read");
    let list = script.split("MODELS=\"\n").nth(1).expect("the list");
    let mut listed: Vec<&str> = list.split('"').next().expect("its end").lines().collect();
    listed.sort();
    assert_eq!(models, listed);
    // Its models are explored under their own bounds, whatever the caller's
    // shell says, and a red input's smaller one reaches each.
    let unset = "unset SUPDB_LOOM_PREEMPTIONS LOOM_MAX_PERMUTATIONS LOOM_MAX_DURATION LOOM_CHECKPOINT_FILE\n";
    let first = script.find("\nrun \"$root\"").expect("the tree's run");
    assert!(script[..first].contains(unset), "a caller's bound is kept");
    // Its logs are read by their lines, which a workflow's colours break.
    let plain = "\nexport CARGO_TERM_COLOR=never\n";
    assert!(script[..first].contains(plain), "a coloured log");
    for f in ["src/db/loom_models.rs", "src/db/pager.rs"] {
        let text = std::fs::read_to_string(root().join(f)).expect("read");
        let bounds = text.matches("preemption_bound = ").count();
        let least = text.matches(".min(most));").count() + text.matches("(most.min(").count();
        let asks = text.matches("env::var(\"SUPDB_LOOM_PREEMPTIONS\")").count();
        assert_eq!((bounds, least, asks), (1, 1, 1), "{f}: a bound of its own");
    }
    let red = script.replace("\\\n", "");
    for m in &models {
        let has = |l: &str| l.starts_with("red ") && l.split_whitespace().any(|w| w == m);
        assert!(
            red.lines().any(has),
            "{m} has no red input in scripts/loom.sh"
        );
    }
}

/// The miri group's verdict over a stand-in for cargo: every test it is to run
/// has to end ok, its red input has to be stopped, and a module that has a
/// case for Miri has to have a test.
#[test]
fn the_miri_group_is_red_for_each_thing_it_holds() {
    let at = common::scratch("miri");
    for d in ["bin", "scripts", "src", "tests", "examples"] {
        std::fs::create_dir_all(at.join(d)).expect("made");
    }
    for f in ["scripts/miri.sh", "scripts/said.py"] {
        std::fs::copy(root().join(f), at.join(f)).expect("copied");
    }
    let cargo = r#"#!/bin/sh
case "$*" in
  *" --version") exit 0 ;;
  *" --list") cat ../list 2>/dev/null || cat list; exit 0 ;;
esac
for name; do :; done
case "$name $STAND_IN" in
  *red_for_miri*" lets the red pass") echo "test result: ok. 1 passed; 0 failed" ;;
  *red_for_miri*) echo "error: Undefined Behavior: a read past the end"; exit 1 ;;
  *::b" fails") echo "test $name ... FAILED"; exit 101 ;;
  *::b" is stopped") echo "error: Undefined Behavior: a stray read"; echo " --> src/a.rs"; exit 1 ;;
  *::b" ends badly") echo "test result: ok. 1 passed; 0 failed"; exit 1 ;;
  *::b" ran none") echo "test result: ok. 0 passed; 0 failed" ;;
  *) echo "test result: ok. 1 passed; 0 failed" ;;
esac
"#;
    let list = "blob::tests::a_segment_reads_wherever_its_bytes_lie: test\nblob::tests::other: test\nflatindex::tests::a: test\nflatindex::tests::b: test\n";
    for (f, text) in [
        ("bin/cargo", cargo),
        // A Mac has neither, and the group runs on Linux.
        ("bin/timeout", "#!/bin/sh\nshift\nexec \"$@\"\n"),
        ("bin/nproc", "#!/bin/sh\necho 2\n"),
        ("scripts/tsan.sh", "echo nightly\n"),
        ("list", list),
        ("src/flatindex.rs", "// cfg!(miri)\n"),
        ("Cargo.toml", ""),
        ("Cargo.lock", ""),
    ] {
        std::fs::write(at.join(f), text).expect("written");
    }
    let run = |how: &str| {
        let sh = "chmod +x bin/* && PATH=\"$PWD/bin:$PATH\" sh scripts/miri.sh 2>&1";
        let out = std::process::Command::new("sh")
            .args(["-c", sh])
            .current_dir(&at)
            .env("STAND_IN", how)
            .output()
            .expect("a shell");
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        (out.status.code(), said)
    };
    let (code, said) = run("");
    assert_eq!(code, Some(0), "{said}");
    assert!(said.ends_with("miri: ok (3 tests)\n"), "{said}");
    assert!(!said.contains("other"), "{said}");
    for (how, words) in [
        ("fails", "  | test flatindex::tests::b ... FAILED"),
        ("is stopped", "  |  --> src/a.rs"),
        ("ran none", "failed: flatindex::tests::b: exit 0"),
        ("ends badly", "failed: flatindex::tests::b: exit 1"),
    ] {
        let (code, said) = run(how);
        assert_eq!(code, Some(1), "{how}: {said}");
        assert!(said.contains(words), "{how}: {said}");
        assert!(
            said.ends_with("miri: 2 of 3 tests ended ok\n"),
            "{how}: {said}"
        );
    }
    let (code, said) = run("lets the red pass");
    assert_eq!(code, Some(1), "{said}");
    assert!(
        said.contains("a read past an end was not stopped"),
        "{said}"
    );
    std::fs::write(at.join("src/bytes.rs"), "// cfg!(miri)\n").expect("written");
    let (code, said) = run("");
    assert_eq!(code, Some(1), "{said}");
    assert!(
        said.contains("src/bytes.rs has a case for Miri and no test"),
        "{said}"
    );
    std::fs::remove_dir_all(&at).expect("removed");
}

/// A crate at `at` whose test binaries are `bins`, shell scripts by name, with
/// what cargo says of their build.
fn stand_in_build(at: &Path, bins: &[(&str, String)]) {
    for d in ["src", "tests"] {
        std::fs::create_dir_all(at.join(d)).expect("made");
    }
    let write = |p: &str, text: &str| std::fs::write(at.join(p), text).expect("written");
    write(
        "Cargo.toml",
        "[package]\nname = \"san\"\nversion = \"0.0.0\"\nedition = \"2021\"\n",
    );
    write("src/lib.rs", "");
    let mut build = String::new();
    for (name, body) in bins {
        write(name, &format!("#!/bin/sh\n{body}\n"));
        if *name != "lib" {
            write(&format!("tests/{name}.rs"), "");
        }
        let kind = if *name == "lib" { "lib" } else { "test" };
        build += &format!(
            "{{\"reason\":\"compiler-artifact\",\"executable\":\"{}\",\"profile\":{{\"test\":true}},\"target\":{{\"kind\":[\"{kind}\"],\"name\":\"{name}\"}}}}\n",
            at.join(name).display()
        );
    }
    build += "{\"reason\":\"build-finished\",\"success\":true}\n";
    write("build.json", &build);
}

/// scripts/sanbins.py in the crate at `at`, over its build, for a leg: its exit
/// and what it says.
fn sanbins(at: &Path, leg: &str, args: &[&str]) -> (Option<i32>, String) {
    let sh = "chmod +x [!.]* && exec python3 \"$@\" < build.json 2>&1";
    let out = std::process::Command::new("sh")
        .args(["-c", sh, "sh"])
        .arg(root().join("scripts/sanbins.py"))
        .args(args)
        .current_dir(at)
        .env("SAN_LEG", leg)
        .output()
        .expect("a shell");
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    (out.status.code(), said)
}

/// What a sanitizer's run says of a binary that failed: the first report
/// whole and the others' summaries, or its failed tests and their panics.
#[test]
fn a_sanitizers_report_is_in_the_runs_own_output() {
    let at = common::scratch("sanbins");
    let bins = [
        ("lib", "echo 'test result: ok. 3 passed; 0 failed'"),
        (
            "fences",
            "echo '==7==ERROR: Sanitizer: use'; echo '  #0 the_reader'; echo 'SUMMARY: first'
echo '==7==ERROR: Sanitizer: use'; echo '  #0 not_said'; echo 'SUMMARY: second'
echo 'test result: ok. 1 passed; 0 failed'",
        ),
        (
            "pins",
            "echo 'test held ... FAILED'; echo \"thread 'held' panicked at src/a.rs:1:2:\"
echo 'the pin let go'; echo; echo 'test result: FAILED. 1 passed; 1 failed'; exit 101",
        ),
    ];
    stand_in_build(&at, &bins.map(|(name, body)| (name, body.to_string())));
    let (code, said) = sanbins(&at, "", &["san", "ERROR: Sanitizer", "logs"]);
    assert_eq!(code, Some(1), "{said}");
    // Two run at a time, and these end together: each one's verdict begins a
    // line, and its report is the lines after it.
    let lines: Vec<&str> = said.lines().collect();
    for (verdict, report) in [
        ("san: lib: 3 passed in ", ""),
        (
            "san: fences: 2 reports (",
            "  | ==7==ERROR: Sanitizer: use\n  |   #0 the_reader\n  | SUMMARY: first\n  | 1 further reports:\n  | SUMMARY: second",
        ),
        (
            "san: pins: its tests failed (",
            "  | test held ... FAILED\n  | thread 'held' panicked at src/a.rs:1:2:\n  | the pin let go",
        ),
    ] {
        let at = lines.iter().position(|l| l.starts_with(verdict));
        let at = at.unwrap_or_else(|| panic!("no line begins {verdict:?}:\n{said}"));
        let report: Vec<&str> = report.lines().collect();
        assert!(lines[at + 1..].starts_with(&report), "{verdict}\n{said}");
    }
    assert!(!said.contains("not_said"), "{said}");
    std::fs::remove_dir_all(&at).expect("removed");
}

/// A line that says the sanitizer's own runtime failed is red though the
/// binary's tests pass and it ends well, as where a test's forked child died,
/// and is printed; a refused allocation's warning is not one.
#[test]
fn a_sanitizers_own_failure_is_red() {
    let at = common::scratch("sandied");
    let run = |line: &str| {
        let body = format!(
            "echo 'test a ... ok'; echo '{line}'; echo '  #0 the_child'
echo 'test result: ok. 1 passed; 0 failed'"
        );
        stand_in_build(&at, &[("lib", body)]);
        sanbins(&at, "", &["san", "WARNING: ThreadSanitizer: ", "logs"])
    };
    for line in [
        "ThreadSanitizer: CHECK failed: registry.cpp:364 (tid=7)",
        "FATAL: ThreadSanitizer: unexpected memory mapping",
        "==7==FATAL: ThreadSanitizer: starting new threads",
        "test b ... AddressSanitizer: CHECK failed: asan.cpp:1",
        "AddressSanitizer:DEADLYSIGNAL",
    ] {
        let (code, said) = run(line);
        assert_eq!(code, Some(1), "{line}: {said}");
        let words = "san: lib: the sanitizer's own runtime failed, 1 times (";
        assert!(said.contains(words), "{line}: {said}");
        let printed = format!("\n  | {line}\n  |   #0 the_child\n");
        assert!(said.contains(&printed), "{line}: {said}");
    }
    let (code, said) = run("==7==WARNING: AddressSanitizer failed to allocate 0x40 bytes");
    assert_eq!(code, Some(0), "{said}");
    std::fs::remove_dir_all(&at).expect("removed");
}

/// The legs of a sanitizer's run build what they name, run each test once
/// between them, and say which they were and how many tests; one that would
/// run nothing, or another number of tests than its own, is red.
#[test]
fn a_sanitizers_legs_run_each_test_once() {
    let at = common::scratch("sanlegs");
    // libtest as far as the runner asks it: the tests it has, and those named
    // or every one run, but the skipped, each noted.
    let of = |tests: &str, fewer: u32| {
        format!(
            "[ \"$*\" != --list ] || {{ for t in {tests}; do echo \"$t: test\"; done; exit; }}
skip=' '
while [ \"$1\" = --skip ]; do skip=\"$skip$2 \"; shift 2; done
[ \"$1\" != --exact ] || shift
[ $# -gt 0 ] || set -- {tests}
n=0
for t; do
  case \"$skip\" in *\" $t \"*) continue ;; esac
  n=$((n + 1)); echo \"$(basename \"$0\")::$t\" >> ran
done
echo \"test result: ok. $((n - {fewer})) passed; 0 failed; 0 ignored; 0 measured\""
        )
    };
    let bins = [
        ("fences", of("m::a m::b", 0)),
        ("lib", of("a b c d e f g h i j", 0)),
        ("pins", of("one", 0)),
        ("short", of("x y", 1)),
    ];
    stand_in_build(&at, &bins);
    let args = [
        "san",
        "ERROR: Sanitizer",
        "logs",
        "short=it is short",
        "lib::j*=it waits",
    ];
    let build = |leg: &str| sanbins(&at, leg, &["--build", "short=it is short"]);
    let ran = || {
        let ran = std::fs::read_to_string(at.join("ran")).expect("tests ran");
        std::fs::remove_file(at.join("ran")).expect("removed");
        let mut ran: Vec<String> = ran.lines().map(str::to_string).collect();
        ran.sort_unstable();
        ran
    };
    // The whole, less what is left out.
    let what = "--test fences --lib --test pins\n".to_string();
    assert_eq!(build(""), (Some(0), what));
    let (code, said) = sanbins(&at, "", &args);
    assert_eq!(code, Some(0), "{said}");
    assert!(
        said.contains("san: short is not run: it is short\nsan: lib: not run: it waits: j\n"),
        "{said}"
    );
    assert!(
        said.ends_with("san: ok (3 binaries, 12 tests, no report)\n"),
        "{said}"
    );
    let whole = ran();
    assert_eq!(whole.len(), 12, "{whole:?}");
    // The same in legs.
    for (leg, what) in [
        ("red lib 1/3 fences", "--lib --test fences\n"),
        ("lib 2/3", "--lib\n"),
        ("lib 3/3", "--lib\n"),
        ("but fences lib", "--test pins\n"),
    ] {
        assert_eq!(build(leg), (Some(0), what.to_string()));
        let (code, said) = sanbins(&at, leg, &args);
        assert_eq!(code, Some(0), "{leg}: {said}");
        let last = said.lines().last().unwrap_or_default();
        let named =
            last.starts_with("san: ok (") && last.contains(&format!("of the leg `{leg}`, "));
        assert!(named && !last.contains(", 0 tests"), "{said}");
    }
    assert_eq!(ran(), whole);
    // Nothing to run, and each thing a leg may not name.
    let parts = (1..=5).map(|k| sanbins(&at, &format!("pins {k}/5"), &args));
    let (green, red): (Vec<_>, Vec<_>) = parts.partition(|(code, _)| *code == Some(0));
    assert_eq!((green.len(), red.len()), (1, 4));
    assert!(
        red.iter().all(|(_, s)| s.contains("has no test")),
        "{red:?}"
    );
    for (leg, words) in [
        ("short", "nothing to run: it is short"),
        ("red", "no test binary: none is named"),
        ("but fences lib pins short", "no test binary: none is named"),
        ("links", "no test binary: links"),
        ("lib 4/3", "no test binary: 4/3"),
        ("but links", "no test binary: links"),
    ] {
        for (code, said) in [build(leg), sanbins(&at, leg, &args)] {
            assert_eq!(code, Some(1), "{leg}: {said}");
            assert!(said.contains(words), "{leg}: {said}");
        }
    }
    // A part that ran fewer than its own, a binary the build did not make, and
    // a name left out that nothing has.
    let made = std::fs::read_to_string(at.join("build.json")).expect("the build");
    let (code, said) = sanbins(&at, "short 1/1", &args[..3]);
    assert_eq!(code, Some(1), "{said}");
    assert!(said.contains("ran 1 tests of the 2"), "{said}");
    let without: String = (made.lines())
        .filter(|l| !l.contains("\"pins\""))
        .map(|l| format!("{l}\n"))
        .collect();
    std::fs::write(at.join("build.json"), without).expect("written");
    let (code, said) = sanbins(&at, "pins", &args);
    assert_eq!(code, Some(1), "{said}");
    assert!(
        said.contains("the build made no test binary pins"),
        "{said}"
    );
    let (code, said) = sanbins(
        &at,
        "fences",
        &[&args[..3], &["fences::m::c*=why"]].concat(),
    );
    assert_eq!(code, Some(1), "{said}");
    assert!(said.contains("fences::m::c*: no such test"), "{said}");
    let (code, said) = sanbins(&at, "", &["--build", "links=why"]);
    assert_eq!(code, Some(1), "{said}");
    assert!(said.contains("links: no such binary"), "{said}");
    std::fs::remove_dir_all(&at).expect("removed");
}

/// The thread sanitizer's red inputs, over stand-ins for cargo and rustup:
/// they run where no leg is named and in the leg that names them, and one that
/// is not reported ends the run; another leg says that it runs none.
#[test]
fn the_red_inputs_run_in_the_leg_that_names_them() {
    let at = common::scratch("sanred");
    for d in [
        "bin",
        "scripts",
        "examples",
        "sysroot/lib/rustlib/src/rust/library",
    ] {
        std::fs::create_dir_all(at.join(d)).expect("made");
    }
    for f in ["scripts/tsan.sh", "scripts/sanbins.py", "scripts/said.py"] {
        std::fs::copy(root().join(f), at.join(f)).expect("copied");
    }
    let of_one = "echo 'test result: ok. 1 passed; 0 failed'".to_string();
    stand_in_build(&at, &[("shared", of_one)]);
    // The script leaves some of the tree's binaries out by name.
    let bins = std::fs::read_dir(root().join("tests")).expect("tests/");
    let bins = bins.map(|e| PathBuf::from(e.expect("an entry").file_name()));
    let bins = bins.filter(|f| f.extension().is_some_and(|e| e == "rs"));
    let mut meta = "{\"kind\":[\"lib\"],\"name\":\"san\"}".to_string();
    for f in bins {
        let name = f
            .file_stem()
            .expect("a name")
            .to_string_lossy()
            .into_owned();
        meta += &format!(",{{\"kind\":[\"test\"],\"name\":\"{name}\"}}");
    }
    let cargo = r#"#!/bin/sh
case "$* $STAND_IN" in
  metadata*) cat meta.json; exit ;;
  *" --no-run "*) cat build.json; exit ;;
  *" --lib "*" lets the race pass" | *" --test shared "*" lets the box pass") ;;
  *" --lib "*) echo "WARNING: ThreadSanitizer: data race"; echo "  #1 <MemTable>::lean_read"; echo SUMMARY ;;
  *" --test shared "*) echo "WARNING: ThreadSanitizer: heap-use-after-free"; echo SUMMARY ;;
esac
echo "test result: ok. 1 passed; 0 failed"
"#;
    let rustup = "#!/bin/sh\nsed -n 's/^NIGHTLY=\\(.*\\)$/\\1-here/p' scripts/tsan.sh\n";
    let uname = "#!/bin/sh\n[ \"$1\" = -m ] && echo x86_64 || echo Linux\n";
    for (f, text) in [
        ("bin/cargo", cargo),
        ("bin/rustup", rustup),
        ("bin/rustc", "#!/bin/sh\necho \"$PWD/sysroot\"\n"),
        ("bin/uname", uname),
        ("scripts/edit.py", ""),
        ("Cargo.lock", ""),
        (
            "meta.json",
            &format!("{{\"packages\":[{{\"targets\":[{meta}]}}]}}"),
        ),
    ] {
        std::fs::write(at.join(f), text).expect("written");
    }
    let run = |leg: &str, how: &str| {
        let sh = "chmod +x bin/* shared && PATH=\"$PWD/bin:$PATH\" sh scripts/tsan.sh 2>&1";
        let out = std::process::Command::new("sh")
            .args(["-c", sh])
            .current_dir(&at)
            .env("SAN_LEG", leg)
            .env("STAND_IN", how)
            .output()
            .expect("a shell");
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        (out.status.code(), said)
    };
    let reported = "tsan: the red input reports 1 data races at the plain lean read
tsan: the red input reports a read of a freed box\n";
    let (code, said) = run("red shared", "");
    assert_eq!(code, Some(0), "{said}");
    assert!(said.starts_with(reported), "{said}");
    let ok = "tsan: ok (1 binaries of the leg `red shared`, 1 tests, no report)\n";
    assert!(said.ends_with(ok), "{said}");
    let (code, said) = run("shared", "lets the race pass");
    assert_eq!(code, Some(0), "{said}");
    assert!(
        said.starts_with("tsan: the red inputs are not run here"),
        "{said}"
    );
    for leg in ["", "red shared"] {
        for (how, words) in [
            ("lets the race pass", "a plain lean read reported no race"),
            (
                "lets the box pass",
                "a read of a freed box was not reported",
            ),
        ] {
            let (code, said) = run(leg, how);
            assert_eq!(code, Some(1), "{leg}, {how}: {said}");
            assert!(said.contains(words), "{leg}, {how}: {said}");
            assert!(!said.contains("tsan: ok"), "{leg}, {how}: {said}");
        }
    }
    std::fs::remove_dir_all(&at).expect("removed");
}

/// What a sanitizer's script leaves out by a name no test has, given the
/// functions of each test binary's sources.
fn left_out_of_nothing(sh: &str, fns: &dyn Fn(&str) -> BTreeSet<String>) -> Vec<String> {
    let args = sh.lines().skip_while(|l| *l != "set -- \\").skip(1);
    let args = args.take_while(|l| l.starts_with("  \""));
    let mut bad = Vec::new();
    let mut read = 0;
    // The odd pieces are what stands in quotes; a reason holds no quote.
    for arg in args.flat_map(|l| l.split('"').skip(1).step_by(2)) {
        read += 1;
        let Some((name, _)) = arg.split_once('=') else {
            bad.push(format!("{arg}: no reason"));
            continue;
        };
        let (bin, test) = name.split_once("::").unwrap_or((name, "*"));
        // The last of a test's names is its function's, but where a pattern
        // stands for it: the module's, whose file it is.
        let last = test.rsplit("::").find(|w| *w != "*").unwrap_or("*");
        let (head, tail) = last.split_once('*').unwrap_or((last, last));
        let is = |f: &String| f.starts_with(head) && f.ends_with(tail);
        if !fns(bin).iter().any(is) {
            bad.push(format!("{name}: no such test"));
        }
    }
    if read < 10 {
        bad.push(format!("{read} names read of what the script leaves out"));
    }
    bad
}

/// What a sanitizer's run leaves out is there to be left out, which the run
/// itself finds only after a merge; and a test that locks its process's pages,
/// which a sanitizer answers for the kernel, is left out of both.
#[test]
fn what_a_sanitizer_leaves_out_is_in_the_tree() {
    let word = |l: &str, before: &str| {
        let at = l.find(before)?;
        let name = l[at + before.len()..].split(|c: char| !(c.is_alphanumeric() || c == '_'));
        name.map(str::to_string).next().filter(|n| !n.is_empty())
    };
    let lib: Vec<String> = sources(&root()).into_values().collect();
    let named = |text: &str| -> BTreeSet<String> {
        (text.lines())
            .filter_map(|l| word(l, "fn ").or_else(|| word(l, "mod ")))
            .collect()
    };
    let of_lib: BTreeSet<String> = lib.iter().flat_map(|t| named(t)).collect();
    let fns = |bin: &str| match std::fs::read_to_string(root().join(format!("tests/{bin}.rs"))) {
        _ if bin == "lib" => of_lib.clone(),
        Ok(text) => named(&text),
        Err(_) => BTreeSet::new(),
    };
    let locks: Vec<String> = (lib.iter())
        .flat_map(|t| {
            let lines: Vec<&str> = t.lines().collect();
            (0..lines.len())
                .filter(|&i| lines[i].contains("libc::mlockall("))
                .filter_map(|i| lines[..i].iter().rev().find_map(|l| word(l, "fn ")))
                .collect::<Vec<_>>()
        })
        .collect();
    assert_eq!(locks, ["the_child_reads_through_a_cache_of_locked_pages"]);
    for script in ["scripts/tsan.sh", "scripts/asan.sh"] {
        let sh = std::fs::read_to_string(root().join(script)).expect(script);
        assert_eq!(left_out_of_nothing(&sh, &fns), Vec::<String>::new());
        for t in [
            locks[0].as_str(),
            "a_process_that_locks_its_memory_gets_the_caches_back",
        ] {
            let line = format!("\n  \"lib::db::pager::tests::{t}=$locked\" \\\n");
            assert!(sh.contains(&line), "{script}: {t} is not left out");
            let gone = sh.replacen(&format!("::{t}="), "::a_name_no_test_has=", 1);
            assert_eq!(left_out_of_nothing(&gone, &fns).len(), 1, "{t}");
        }
    }
}

/// The edit loop on a machine perf cannot time on runs the rest of its tier
/// and names what it left out; asked for by name, perf is run and says so.
#[test]
fn the_dev_tier_elsewhere_names_the_perf_it_left_out() {
    let at = common::scratch("dev");
    for d in ["bin", "scripts"] {
        std::fs::create_dir_all(at.join(d)).expect("made");
    }
    let check = std::fs::read_to_string(root().join("scripts/check.sh")).expect("check.sh");
    std::fs::write(at.join("scripts/check.sh"), check).expect("written");
    let tier = "import os, sys\nprint(*sys.argv[1:], '|', os.environ.get('SUPDB_TIER_LEFT'))\n";
    std::fs::write(at.join("scripts/tier.py"), tier).expect("written");
    let run = |machine: &str, asked: &str| {
        let sh = format!(
            "printf '#!/bin/sh\\necho {machine}\\n' > bin/uname && chmod +x bin/uname && \
             PATH=\"$PWD/bin:$PATH\" sh scripts/check.sh dev {asked}"
        );
        let out = std::process::Command::new("sh")
            .args(["-c", &sh])
            .current_dir(&at)
            .env_remove("SUPDB_TIER_LEFT")
            .output()
            .expect("a shell");
        String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned()
    };
    for elsewhere in ["Darwin arm64", "Darwin x86_64", "Linux aarch64"] {
        let said = run(elsewhere, "");
        assert!(
            said.starts_with("dev 0 unit unit-two | perf, which runs on"),
            "{said}"
        );
    }
    assert_eq!(
        run("Linux x86_64", ""),
        "dev 0 unit unit-two perf=5m | None\n"
    );
    assert_eq!(run("Darwin arm64", "perf"), "dev 15 perf=5m | None\n");
    std::fs::remove_dir_all(&at).expect("removed");
}

/// A test that waits for the processors to show a reordering asks for it
/// neither under qemu nor in the cover group's build, whose counts between
/// the pair's store and load hide it: the lines of `text` that ask where no
/// attribute, the assertion's or its function's, says both.
fn asked_under_cover(text: &str) -> Vec<usize> {
    asked_but_under(text, "not(any(supdb_emulated, supdb_cover")
}

/// The lines of `text` that ask the processors for a reordering where no
/// attribute, the assertion's or its function's, holds `kept`.
fn asked_but_under(text: &str, kept: &str) -> Vec<usize> {
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    (0..lines.len())
        .filter(|&i| lines[i].contains("\"the processors never showed the pair's outcome\""))
        .filter(|&i| !stands_under(&lines, i, kept))
        .map(|i| i + 1)
        .collect()
}

/// Whether an attribute of the statement at `i` of `lines`, each trimmed, or
/// of the function it stands in holds `kept`.
fn stands_under(lines: &[&str], i: usize, kept: &str) -> bool {
    // The attributes of the item or the statement that ends at line `to`:
    // up to the end of what stands before it, less the comments.
    let above = |to: usize| {
        let from = (lines[..to].iter())
            .rposition(|l| l.is_empty() || l.ends_with([';', '}', '{']))
            .map_or(0, |l| l + 1);
        let own = lines[from..to].iter().filter(|l| !l.starts_with("//"));
        own.copied().collect::<String>()
    };
    let before = |w: &str| {
        w.starts_with("pub")
            || w.ends_with(')')
            || ["unsafe", "const", "async", "extern", "\"C\""].contains(&w)
    };
    let is_fn = |l: &&str| {
        (l.split_once("fn ")).is_some_and(|(head, _)| head.split_whitespace().all(before))
    };
    let item = lines[..i].iter().rposition(is_fn);
    above(i).contains(kept) || item.is_some_and(|f| above(f).contains(kept))
}

#[test]
fn no_reordering_is_asked_for_in_the_cover_groups_build() {
    let (mut asked, mut errs) = (0, Vec::new());
    for (file, text) in sources(&root()) {
        asked += text
            .matches("the processors never showed the pair's outcome")
            .count();
        errs.extend(
            asked_under_cover(&text)
                .iter()
                .map(|l| format!("{file}:{l}")),
        );
    }
    assert!(errs.is_empty(), "asked for under cover: {errs:?}");
    assert!(asked >= 9, "{asked} read");
    let ask = "assert!(m > 0, \"the processors never showed the pair's outcome\");";
    let kept = "#[cfg(not(any(supdb_emulated, supdb_cover)))]\n";
    assert!(asked_under_cover(&format!("{kept}{ask}")).is_empty());
    let whole = "#[cfg(all(\n    not(any(supdb_emulated, supdb_cover, supdb_tsan)),\n    unix\n))]\n#[test]\n";
    let within = |head: &str| format!("{head}fn a() {{\n    let m = 0;\n    {ask}\n}}\n");
    assert!(asked_under_cover(&within(whole)).is_empty());
    for bad in [
        ask.to_string(),
        format!("#[cfg(not(supdb_emulated))]\n{ask}"),
        format!("{kept}let a = 1;\n{ask}"),
        within(""),
        format!(
            "{}\n{}",
            within(whole),
            within("").replace("fn a", "unsafe fn b")
        ),
        within("#[cfg(not(supdb_emulated))]\n#[test]\n"),
        within(&format!("// {kept}#[test]\n")),
        within(&format!("{whole}fn b() {{}}\n\n#[test]\n")),
    ] {
        assert_eq!(asked_under_cover(&bad).len(), 1, "{bad}");
    }
}

/// The names that scripts/tsan.sh, `sh`, leaves the library's litmus tests
/// out by, a `*` in one standing for anything.
fn litmus_left_out(sh: &str) -> Vec<&str> {
    (sh.lines())
        .filter_map(|l| {
            l.trim()
                .strip_prefix("\"lib::")?
                .split_once("=$litmus\"")
                .map(|(name, _)| name)
        })
        .collect()
}

/// Whether `name` is one that `glob` stands for.
fn stands_for(glob: &str, name: &str) -> bool {
    match glob.split_once('*') {
        None => glob == name,
        Some((head, rest)) => name.strip_prefix(head).is_some_and(|tail| {
            (0..=tail.len()).any(|at| tail.is_char_boundary(at) && stands_for(rest, &tail[at..]))
        }),
    }
}

/// The name the test harness gives the function that line `at` of `file`
/// stands in: the file's module, those of the file it is within, its own.
fn test_name(file: &str, text: &str, at: usize) -> String {
    let path = file.trim_start_matches("src/").trim_end_matches(".rs");
    let mut name: Vec<String> = (path.split('/'))
        .enumerate()
        .filter(|&(i, part)| !(i == 1 && part == "tests"))
        .map(|(_, part)| part.to_string())
        .collect();
    let lines: Vec<&str> = text.lines().collect();
    let indent = |l: &str| l.len() - l.trim_start().len();
    let word = |l: &str, kind: &str| {
        let rest = l.trim_start().strip_prefix(kind)?;
        let end = rest.find(|c: char| c != '_' && !c.is_alphanumeric());
        Some(rest[..end.unwrap_or(rest.len())].to_string())
    };
    let (mut within, mut inner) = (indent(lines[at - 1]), Vec::new());
    for l in lines[..at - 1].iter().rev() {
        if l.trim().is_empty() || indent(l) >= within {
            continue;
        }
        let named = if inner.is_empty() { "fn " } else { "mod " };
        if let Some(n) = word(l, named) {
            inner.push(n);
            within = indent(l);
        }
    }
    name.extend(inner.into_iter().rev());
    name.join("::")
}

/// The sanitizer's work between a pair's store and its load hides most
/// reorderings, and `litmus::missed_of` cuts the rounds under it, so a test
/// that asks for one there passes by luck: it says `supdb_tsan` with the
/// other two, or scripts/tsan.sh leaves it out by name.
#[test]
fn no_reordering_is_asked_for_under_the_thread_sanitizer() {
    const KEPT: &str = "not(any(supdb_emulated, supdb_cover, supdb_tsan))";
    let sh = std::fs::read_to_string(root().join("scripts/tsan.sh")).expect("tsan.sh reads");
    let out = litmus_left_out(&sh);
    assert!(out.len() >= 3, "{out:?}");
    let asked = |file: &str, text: &str| -> Vec<String> {
        (asked_but_under(text, KEPT).iter())
            .map(|&l| test_name(file, text, l))
            .filter(|name| !out.iter().any(|glob| stands_for(glob, name)))
            .collect()
    };
    let src = source_files(&root());
    let errs: Vec<String> = src.iter().flat_map(|(f, t)| asked(f, t)).collect();
    assert!(errs.is_empty(), "asked for under tsan: {errs:?}");

    // Each of the two that stand under no such name, as it was.
    for (file, name) in [
        (
            "src/db/tests/wakes.rs",
            "db::wakes::a_wake_and_a_waiter_without_the_fences_can_miss_each_other",
        ),
        (
            "src/db/blocks.rs",
            "db::blocks::tests::a_block_and_a_top_set_relaxed_can_miss_each_other",
        ),
    ] {
        let was = src[file].replace("supdb_cover, supdb_tsan", "supdb_cover");
        assert_eq!(asked(file, &was), [name]);
    }
    // And one that a name covers, moved to where none does.
    let quiet = &src["src/db/tests/quiet_litmus.rs"];
    assert!(asked("src/db/tests/quiet_litmus.rs", quiet).is_empty());
    assert!(!asked("src/db/tests/quiet.rs", quiet).is_empty());
}

/// Every cargo line of the coverage run takes the cipher, without which the
/// cipher's tests are no tests, and its ranges of the fuzz are the test
/// group's.
#[test]
fn the_coverage_run_is_the_test_groups_with_the_cipher() {
    let read = |p: &str| {
        let sh = std::fs::read_to_string(root().join(p)).expect("a script reads");
        let code = sh.replace("\\\n", " ");
        (code.lines().map(str::trim))
            .filter(|l| !l.starts_with('#'))
            .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect::<Vec<_>>()
    };
    let cover = read("scripts/cover.sh");
    let cargo: Vec<_> = (cover.iter())
        .filter(|l| l.contains("cargo test "))
        .collect();
    assert_eq!(cargo.len(), 3, "{cargo:?}");
    for l in cargo {
        assert!(l.contains(" --features cipher "), "{l}");
    }
    let of = |lines: &[String], head: &str| {
        let mut got: Vec<Vec<String>> = (lines.iter())
            .filter_map(|l| l.strip_prefix(head))
            .map(|l| {
                let switches = l.split(' ').filter(|w| w.starts_with("ZFUZZ_"));
                switches.map(str::to_string).collect()
            })
            .collect();
        got.sort();
        got
    };
    let check = read("scripts/check.sh");
    let from = (check.iter().position(|l| l == "fuzz_ranges() {")).expect("fuzz_ranges");
    let len = (check[from..].iter().position(|l| l == "}")).expect("its end");
    let test = of(&check[from..from + len], "fuzz_seeds fuzz_range ");
    assert_eq!(test.len(), 4, "{test:?}");
    assert_eq!(of(&cover, "range "), test);
}

/// The oldest Rust the crate builds with, as a reader of the usage guide
/// is told it.
#[test]
fn the_usage_guide_names_the_oldest_rust() {
    let read = |f: &str| std::fs::read_to_string(root().join(f)).unwrap_or_else(|e| panic!("{e}"));
    let manifest = read("Cargo.toml");
    let oldest = manifest
        .lines()
        .find_map(|l| l.strip_prefix("rust-version = \"")?.strip_suffix('"'));
    let said = format!(
        "It needs Rust {} or later.",
        oldest.expect("a rust-version")
    );
    assert!(read("docs/rust.md").contains(&said), "no {said:?}");
}

/// The gate's ranges of the fuzz go through one function of check.sh
/// (`fuzz_seeds`), which is red where the test it names did not run: libtest
/// answers 0 to a filter that matches nothing.
#[test]
fn a_fuzz_range_that_ran_no_test_is_red() {
    let sh = std::fs::read_to_string(root().join("scripts/check.sh")).expect("check.sh reads");
    let code: Vec<&str> = sh.lines().filter(|l| !l.trim().starts_with('#')).collect();
    let at = code.iter().position(|l| l.starts_with("fuzz_seeds() {"));
    let at = at.expect("check.sh has no fuzz_seeds");
    let end = at + code[at..].iter().position(|l| *l == "}").expect("its end");
    let fuzz = |l: &&&str| l.contains("--test fuzz") || l.contains(" fuzz_range -- ");
    let outside = code[..at].iter().chain(&code[end..]).filter(fuzz).count();
    assert_eq!(outside, 0, "a range of the fuzz past fuzz_seeds");
    // `env`, which starts cargo there, stood in for by what cargo says.
    let ran = |said: &str| {
        let run = format!(
            "{}\nenv() {{ printf '{said}\\n'; }}\nfuzz_seeds fuzz_range cipher ZFUZZ_FROM=0",
            code[at..=end].join("\n")
        );
        let out = std::process::Command::new("sh")
            .args(["-euc", &run])
            .output();
        out.expect("sh runs").status.success()
    };
    let one = ran("running 1 test\\ntest fuzz_range ... ok");
    let none = ran("running 0 tests\\n\\ntest result: ok. 0 passed; 0 failed");
    assert!(one, "a range that ran is red");
    assert!(!none, "a range that ran nothing is green");
}

// ---------------------------------------------------------------------------
// The seal's tokens (`CLAUDE.md`, *The door and the wall*). The compiler refuses a whole
// borrow outside its reader because only that reader can make the token the
// borrow takes; what the compiler cannot see is the token's own module
// growing a second way to make one (a derive, an impl, a function that
// hands one out), a token made by unsafe code, or a new caller inside the
// reader's own module. The seal's words are names nothing else in the tree
// uses (`SEAL_CALLS`' calls and `SEAL_WORDS`), so this reads each as an
// identifier wherever it stands -- in a path, a call by type, a function
// value, a macro's tokens -- with comments and literals aside, and holds
// every line that names one to a site listed for it, by file and scope
// (`SEAL_CALLS`, `SEAL_DECLS`), a declaration's word by the item it stands
// in as well (a `use`, an impl's header, a call's signature, a token's
// module), and each listed scope to one function of its file. Nothing is
// keyed by a line's text, so rustfmt rewrapping a listed line cannot turn
// it red. A token is made only inside the parentheses of the call it is
// for, read on the file's flat text with whitespace aside. Outside the
// crate, where only unsafe code can make a token, `lend_at` is not named at
// all. What it cannot read is a name a macro builds from pieces
// (`concat_idents!` is unstable, `paste` is no dependency), code from
// outside a listed file, which is the wall's to refuse, and a closure: a
// listed scope's call inside a closure, or a function value of one, is the
// scope's as the lexer has it, so a listed reader that returns such a
// closure hands the borrow out (a nested `fn` is a scope of its own and
// is refused). What a listed scope returns is read in review.

/// The names a token or the readers' trait is reached by: the token
/// modules, the names the tokens are imported and re-exported under, the
/// address token, and the trait's module. The calls are `SEAL_CALLS`'.
const SEAL_WORDS: &[&str] = &[
    "lend_seal",
    "LendToken",
    "OrdLendToken",
    "StrideLendToken",
    "BaseAddressToken",
    "whole_map_readers",
];

/// The names a `use` of a seal's word may bind: the re-exports'.
const SEAL_BOUND: &[&str] = &["LendToken", "OrdLendToken", "StrideLendToken"];

/// The token modules: the file, the module path the constructor is
/// confined to.
const SEAL_TOKENS: &[(&str, &str)] = &[
    ("src/blob.rs", "crate::blob"),
    ("src/ordindex.rs", "crate::ordindex"),
    ("src/db/zfile.rs", "crate::db::zfile"),
];

/// The calls, each with its token as it is made inside the call's own
/// parentheses (its last argument, whitespace aside), and the files and
/// scopes of the code that may make it -- the readers of a mapped file or
/// a section whole. A new such reader is a scope added here, in review.
/// One file a row: call | token | file | scopes.
const SEAL_CALLS: &str = "
lend_at        | lend_seal::Token::new() | src/blob.rs     | Sec::lend Sec::get
lend_whole_map | lend_seal::Token::new() | src/ordindex.rs | OrdIndex::over OrdIndex::mapped_heads
lend_whole_map | lend_seal::Token::new() | src/db/zfile.rs | ZFile::stride_lent file_facts
lend_asked_map | lend_seal::Token::new() | src/db/zfile.rs | ZFile::attach_stride ZFile::stride_bytes
lend_asked_map | lend_seal::Token::new() | src/db/zfile.rs | check_stride
base_address   | BaseAddressToken(())    | src/bytes.rs    | MmapBytes::paged
";

/// The scopes that may name a seal's word outside a call, with the words
/// each may name: the token modules, the uses and re-exports of the
/// tokens, the readers' trait and its impls, the definitions of the calls
/// and the signatures that take a token. A word at one of them stands in
/// a `use`, an impl's header or a call's signature, none of which can
/// make a token, or in a token's module or struct, held whole above.
/// `Paging::<item>` is the trait's one-line signature, which the lexer
/// reads as the trait's items since its `;` closes it before the line
/// ends. One scope a row: file | scope | words.
const SEAL_DECLS: &str = "
src/blob.rs     | mod lend_seal             | lend_seal
src/ordindex.rs | mod lend_seal             | lend_seal
src/ordindex.rs | <item>                    | lend_seal OrdLendToken
src/ordindex.rs | InMemory::base_address    | base_address BaseAddressToken
src/db/zfile.rs | mod lend_seal             | lend_seal
src/db.rs       | <item>                    | lend_seal StrideLendToken
src/db/pager.rs | Paged::base_address       | base_address BaseAddressToken
src/db/pager.rs | Stream::base_address      | base_address BaseAddressToken
src/bytes.rs    | <item>                    | lend_seal LendToken OrdLendToken StrideLendToken
src/bytes.rs    | <item>                    | whole_map_readers
src/bytes.rs    | mod whole_map_readers     | whole_map_readers
src/bytes.rs    | Bytes::lend_at            | lend_at LendToken
src/bytes.rs    | MmapBytes::lend_at        | lend_at LendToken
src/bytes.rs    | Paging::base_address      | base_address BaseAddressToken
src/bytes.rs    | CheckedMap::base_address  | base_address BaseAddressToken
src/bytes.rs    | Paging::<item>            | base_address BaseAddressToken
src/bytes.rs    | struct BaseAddressToken   | BaseAddressToken
src/bytes.rs    | MmapBytes::lend_whole_map | lend_whole_map whole_map_readers
src/bytes.rs    | MmapBytes::lend_asked_map | lend_asked_map StrideLendToken
";

/// The impls a seal's word may stand in, by file and header (whitespace
/// aside): the readers' trait for its two tokens. The constructor's impl
/// is the token module's, held whole.
const SEAL_IMPLS: &str = "
src/bytes.rs | impl whole_map_readers::Reader for OrdLendToken
src/bytes.rs | impl whole_map_readers::Reader for StrideLendToken
";

/// A table's rows, each cut at `|` and trimmed.
fn seal_rows(t: &str) -> Vec<Vec<&str>> {
    let rows = t.lines().filter(|l| !l.trim().is_empty());
    rows.map(|l| l.split('|').map(str::trim).collect())
        .collect()
}

/// What a failure tells its author to do.
const SEAL_HELP: &str = "A line above names a word of the seal outside the sites that may. A \
reader that holds a mapped file or a section whole answers nothing under a cipher unless it \
has an arm by the piece (CLAUDE.md, The door and the wall): such a reader is \
a scope added to SEAL_CALLS in tests/source.rs, in review. Anything else asks the source for \
its bytes with `slice_at`, which every kind of source answers.";

fn squash(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The text from `from` to the first of `ends` at depth zero of the
/// parentheses between, and where it stops. Brackets are not counted: a
/// `;` or `{` inside brackets at depth zero of the parentheses ends a span
/// early, which leaves the words after it to the scope they stand in.
fn seal_until(c: &[char], from: usize, ends: &[char]) -> (String, usize) {
    let mut depth = 0i64;
    let mut j = from;
    while j < c.len() {
        match c[j] {
            ch if depth == 0 && ends.contains(&ch) => break,
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        j += 1;
    }
    (c[from..j].iter().collect(), j)
}

/// A file's module `name`, from its line's start to its closing brace,
/// whitespace aside; an error where the file has none or several.
fn seal_module(f: &str, text: &str, name: &str) -> Result<String, String> {
    let code: String = regions(text)
        .iter()
        .map(|l| format!("{}\n", l.code))
        .collect();
    let starts: Vec<usize> = code
        .match_indices(&format!("mod {name}"))
        .map(|(i, _)| i)
        .collect();
    let [start] = starts[..] else {
        return Err(format!(
            "{f}: {} `mod {name}` where one is the seal's",
            starts.len()
        ));
    };
    let at = code[..start].rfind('\n').map_or(0, |i| i + 1);
    let open = code[at..].find('{').map_or(code.len(), |i| at + i);
    let mut depth = 0usize;
    for (i, c) in code[open..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Ok(squash(&code[at..open + i + 1]));
                }
            }
            _ => {}
        }
    }
    Err(format!("{f}: `mod {name}` does not close"))
}

fn seal_check(src: &BTreeMap<String, String>) -> Result<(), String> {
    seal_check_with(src, SEAL_CALLS)
}

/// `seal_check` with the calls' table given, so a case can hold how a
/// table is read.
fn seal_check_with(src: &BTreeMap<String, String>, calls: &str) -> Result<(), String> {
    let mut errs = Vec::new();
    // 1. Each token module is a struct with a private field and one
    // constructor confined to its module: no derive, no impl, no field;
    // and the readers' trait is one empty trait in a private module.
    let mut shapes: Vec<(&str, &str, String)> = SEAL_TOKENS
        .iter()
        .map(|(f, path)| {
            let want = format!(
                "pub(crate) mod lend_seal {{ pub struct Token(()); impl Token {{ \
                 #[inline(always)] pub(in {path}) fn new() -> Token {{ Token(()) }} }} }}"
            );
            (*f, "lend_seal", want)
        })
        .collect();
    shapes.push((
        "src/bytes.rs",
        "whole_map_readers",
        "mod whole_map_readers { pub trait Reader {} }".into(),
    ));
    for (f, name, want) in shapes {
        match seal_module(f, &src[f], name) {
            Ok(got) if got == want => {}
            Ok(got) => errs.push(format!(
                "{f}: `mod {name}` is `{got}`, where the seal's is `{want}`"
            )),
            Err(e) => errs.push(e),
        }
    }
    // 2. The address token: a unit struct with a private field and no
    // derive.
    let bytes = regions(&src["src/bytes.rs"]);
    let defs: Vec<usize> = (0..bytes.len())
        .filter(|&i| bytes[i].scope == "struct BaseAddressToken")
        .collect();
    match defs.as_slice() {
        &[i] => {
            let got = squash(&bytes[i].code);
            if got != "pub(crate) struct BaseAddressToken(());" {
                errs.push(format!("src/bytes.rs: `BaseAddressToken` is `{got}`"));
            }
            for l in bytes[..i].iter().rev().map(|l| l.code.trim()) {
                if !l.is_empty() && !l.starts_with("#[") {
                    break;
                }
                if !l.is_empty() && l != "#[cfg(not(target_family = \"wasm\"))]" {
                    errs.push(format!("src/bytes.rs: `BaseAddressToken` carries `{l}`"));
                }
            }
        }
        d => errs.push(format!(
            "src/bytes.rs: {} definitions of `BaseAddressToken`",
            d.len()
        )),
    }
    // 3. Every line that names a word of the seal is a site listed for it.
    let (calls, decls) = (seal_rows(calls), seal_rows(SEAL_DECLS));
    for (f, text) in src {
        if !f.ends_with(".rs") {
            continue;
        }
        let lines = regions(text);
        let (mut c, mut at) = (Vec::new(), Vec::new());
        for (n, l) in lines.iter().enumerate() {
            for ch in l.flat.chars().chain(['\n']) {
                c.push(ch);
                at.push(n);
            }
        }
        let ws = words(&c);
        let line = |i: usize| &lines[at[i]];
        // The items a declaration may name a word in: a `use`, an impl's
        // header, the signature of a call's definition; and each listed
        // site a function defined once, so no second reader takes its name.
        let mut items = Vec::new();
        let mut defs: BTreeMap<&str, usize> = BTreeMap::new();
        for (k, (i, w)) in ws.iter().enumerate() {
            let next = ws.get(k + 1).map(|x| x.1.as_str()).unwrap_or("");
            let end = match w.as_str() {
                "use" => seal_until(&c, *i, &[';']).1,
                "impl" => seal_until(&c, *i, &['{', ';']).1,
                "fn" if calls.iter().any(|r| r[0] == next) => seal_until(&c, *i, &['{', ';']).1,
                _ => 0,
            };
            if end > 0 {
                items.push((*i, end));
            }
            if w == "fn" && k + 1 < ws.len() {
                let s = line(ws[k + 1].0).scope.as_str();
                // A nested fn's scope is `outer>inner`, which no row lists.
                if s == next || s.ends_with(&format!("::{next}")) {
                    *defs.entry(s).or_default() += 1;
                }
            }
        }
        for r in calls.iter().filter(|r| r[2] == f) {
            for s in r[3].split_whitespace() {
                let n = defs.get(s).copied().unwrap_or(0);
                if n != 1 {
                    let name = s.rsplit(':').next().unwrap_or(s);
                    errs.push(format!(
                        "{f}: {n} definitions of `{name}`, where a site of the seal is one"
                    ));
                }
            }
        }
        let mut say = |i: usize, why: String| {
            let l = line(i);
            errs.push(format!("{f} ({}): `{}` {why}", l.scope, squash(&l.code)));
        };
        let decl = |i: usize, w: &str| {
            decls.iter().any(|r| {
                r[0] == f && r[1] == line(i).scope && r[2].split_whitespace().any(|x| x == w)
            })
        };
        let outside =
            |w: &str| format!("names `{w}`, a word of the seal, outside the sites that may");
        // A call: at a listed site, with its token made in its own
        // parentheses; a definition: at a declaration.
        let mut spans = Vec::new();
        for (k, (i, w)) in ws.iter().enumerate() {
            if !calls.iter().any(|r| r[0] == w) {
                continue;
            }
            if k > 0 && ws[k - 1].1 == "fn" {
                if !decl(*i, w) {
                    say(*i, outside(w));
                }
                continue;
            }
            let l = line(*i);
            let home = calls
                .iter()
                .find(|r| r[0] == w && r[2] == f && r[3].split_whitespace().any(|s| s == l.scope));
            let Some(token) = home.filter(|_| !l.test).map(|r| r[1]) else {
                say(*i, outside(w));
                continue;
            };
            let mut j = i + w.chars().count();
            while j < c.len() && c[j].is_whitespace() {
                j += 1;
            }
            if c.get(j) != Some(&'(') {
                say(*i, format!("names `{w}` without calling it"));
                continue;
            }
            let (_, close) = seal_until(&c, j + 1, &[')']);
            spans.push((j, close));
            // From the first word of the seal inside to the close, so a
            // second token there is text the token is not.
            let made: Option<String> = ws
                .iter()
                .find(|(p, x)| *p > j && *p < close && SEAL_WORDS.contains(&x.as_str()))
                .map(|(p, _)| c[*p..close].iter().filter(|c| !c.is_whitespace()).collect());
            if made.as_deref().map(|m| m.trim_end_matches(',')) != Some(token) {
                say(
                    *i,
                    format!("calls `{w}` with no token made in its parentheses as `{token}`"),
                );
            }
        }
        for (i, w) in &ws {
            // A token's name outside a call: at a declaration, in a module
            // or a struct held whole above, or in a `use`, an impl's header
            // or a call's signature, none of which can make a token.
            if SEAL_WORDS.contains(&w.as_str()) && !spans.iter().any(|(a, b)| a < i && i < b) {
                let s = &line(*i).scope;
                if !decl(*i, w) {
                    say(*i, outside(w));
                } else if !s.starts_with("mod ")
                    && !s.starts_with("struct ")
                    && !items.iter().any(|(a, b)| a <= i && i < b)
                {
                    say(
                        *i,
                        format!("names `{w}` at a declaration of the seal, outside its `use`, its listed impl or its call's signature"),
                    );
                }
            }
            // A `use` of a seal's word binds a re-export's name, one at a
            // time; an impl that names one is listed.
            let (head, _) = match w.as_str() {
                "use" => seal_until(&c, *i, &[';']),
                "impl" => seal_until(&c, *i, &['{', ';']),
                _ => continue,
            };
            let hw = words(&head.chars().collect::<Vec<_>>());
            if !hw.iter().any(|(_, x)| SEAL_WORDS.contains(&x.as_str())) {
                continue;
            }
            let head = squash(&head);
            if w == "impl" {
                if !seal_rows(SEAL_IMPLS)
                    .iter()
                    .any(|r| r[0] == f && r[1] == head)
                {
                    say(
                        *i,
                        "gives a seal's token or the readers' trait an impl".into(),
                    );
                }
            } else {
                let bound = hw.last().map(|(_, x)| x.as_str()).unwrap_or("");
                if head.contains(['{', '*']) || !SEAL_BOUND.contains(&bound) {
                    say(
                        *i,
                        format!(
                            "imports a seal's word as `{bound}`, a name that is not the seal's"
                        ),
                    );
                }
            }
        }
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(format!("{}\n{SEAL_HELP}", errs.join("\n")))
    }
}

/// The Rust files of the tests, the examples and the suite: code outside
/// the crate, which reaches `Bytes::lend_at` by its name alone (the seal's
/// other words are the crate's), with a token made by unsafe code
/// (`std::mem::zeroed()`) since none can be made safely there.
fn outside_sources(root: &Path) -> BTreeMap<String, String> {
    fn walk(dir: &Path, root: &Path, out: &mut BTreeMap<String, String>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<PathBuf> = rd.map(|e| e.expect("an entry").path()).collect();
        entries.sort();
        for p in entries {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if p.is_dir() {
                if name != "target" && !name.starts_with('.') {
                    walk(&p, root, out);
                }
            } else if name.ends_with(".rs") {
                let rel = p
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                let bytes = std::fs::read(&p).expect("a file reads");
                out.insert(rel, String::from_utf8_lossy(&bytes).into_owned());
            }
        }
    }
    let mut out = BTreeMap::new();
    for d in ["tests", "examples", "bench"] {
        walk(&root.join(d), root, &mut out);
    }
    out
}

/// No code outside the crate names `lend_at`: it cannot override it (the
/// token's module is private) and cannot make its token safely, so a call
/// there is one whose token was made by unsafe code.
fn seal_outside_check(out: &BTreeMap<String, String>) -> Result<(), String> {
    let mut errs = Vec::new();
    for (f, text) in out {
        for l in regions(text) {
            if words(&l.flat.chars().collect::<Vec<_>>())
                .iter()
                .any(|(_, w)| w == "lend_at")
            {
                errs.push(format!(
                    "{f} ({}): `{}` names `lend_at` outside the crate",
                    l.scope,
                    squash(&l.code)
                ));
            }
        }
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(errs.join("\n"))
    }
}

#[test]
fn the_seals_tokens_are_made_only_where_they_are_spent() {
    if let Err(e) = seal_check(&sources(&root())) {
        panic!("the seal's tokens:\n{e}");
    }
    let out = outside_sources(&root());
    assert!(
        out.contains_key("tests/blob.rs")
            && out.contains_key("examples/crypt.rs")
            && out.contains_key("bench/src/engines.rs"),
        "the tests, the examples and the suite are read: {:?}",
        out.keys().take(5).collect::<Vec<_>>()
    );
    if let Err(e) = seal_outside_check(&out) {
        panic!("the seal's token outside the crate:\n{e}");
    }
}

/// What the check leaves alone, and must: a listed site as rustfmt may
/// rewrap it, and ordinary code that uses the seal's old words -- `lent`,
/// `lend`, `base` -- for its own things. Every case is run and every
/// refusal said.
#[test]
fn the_seal_leaves_ordinary_code_alone() {
    let src = sources(&root());
    let mut refused = Vec::new();
    let mut green = |what: &str, s: &BTreeMap<String, String>| {
        if let Err(e) = seal_check(s) {
            refused.push(format!("{what}:\n{e}"));
        }
    };
    // A listed signature split over lines, as rustfmt splits one that
    // grows past the width.
    green(
        "a signature split",
        &seal_edit(
            &src,
            "src/bytes.rs",
            "    #[inline]\n    fn lend_at(&self, off: u64, len: usize, _: LendToken) -> Option<&[u8]> {\n        if self.piecewise() {",
            "    #[inline]\n    fn lend_at(\n        &self,\n        off: u64,\n        len: usize,\n        _: LendToken,\n    ) -> Option<&[u8]> {\n        if self.piecewise() {",
        ),
    );
    green(
        "a declaration grown",
        &seal_edit(
            &src,
            "src/bytes.rs",
            "    fn base_address(&self, _: BaseAddressToken) -> *const u8;",
            "    fn base_address(\n        &self,\n        // the token\n        _: BaseAddressToken,\n    ) -> *const u8;",
        ),
    );
    // A listed call rewrapped, its token on a line of its own.
    green(
        "a call rewrapped",
        &seal_edit(
            &src,
            "src/blob.rs",
            "Sec::Lent { off, len } => src.lend_at(*off, *len, lend_seal::Token::new()),",
            "Sec::Lent { off, len } => src.lend_at(\n                *off,\n                *len,\n                lend_seal::Token::new(),\n            ),",
        ),
    );
    // The words as ordinary code has them: a field and a local in a debug
    // assertion of the engine, a method `base` with an argument on
    // another type, by value and by type, and a test that names a local.
    green(
        "the engine's own words",
        &seal_edit(
            &src,
            "src/db.rs",
            "use std::cell::UnsafeCell;\n",
            "use std::cell::UnsafeCell;\n#[allow(dead_code)]\nstruct SealGreen {\n    lent: usize,\n}\n#[allow(dead_code)]\nfn seal_green(to: &SealGreen, n: usize) -> usize {\n    debug_assert!(to.lent <= n);\n    let lend = n - to.lent;\n    debug_assert!(lend <= n, \"lend {lend}\");\n    lend\n}\n",
        ),
    );
    green(
        "another type's base",
        &seal_edit(
            &src,
            "src/db/zfile.rs",
            "use std::sync::Arc;\n",
            "use std::sync::Arc;\n#[allow(dead_code)]\nfn seal_green(codec: &Others, x: u64) -> u64 {\n    codec.base(3) + Others::base(x)\n}\n",
        ),
    );
    green(
        "a test's local",
        &seal_edit(
            &src,
            "src/db/pager.rs",
            "use crate::bytes::{pages_inside, pages_of, Paging};\n",
            "use crate::bytes::{pages_inside, pages_of, Paging};\n#[cfg(test)]\nmod seal_green {\n    #[test]\n    fn a_local() {\n        let lent = [1u8];\n        assert_eq!(lent, [1u8], \"the bytes lent\");\n    }\n}\n",
        ),
    );
    green(
        "a closure named lent",
        &seal_edit(
            &src,
            "src/db/pager.rs",
            "use crate::bytes::{pages_inside, pages_of, Paging};\n",
            "use crate::bytes::{pages_inside, pages_of, Paging};\n#[allow(dead_code)]\nfn others(n: usize) -> usize {\n    let lent = |k: usize| k + 1;\n    if !(lent(n) > 1) {\n        return 0;\n    }\n    let b = Others::base();\n    (0..lent(n)).count() + b\n}\n",
        ),
    );
    // A listed signature grown by a parameter.
    green(
        "a signature grown",
        &seal_edit(
            &src,
            "src/bytes.rs",
            "    fn lend_at(&self, off: u64, len: usize, _: LendToken) -> Option<&[u8]> {\n        if self.piecewise() {",
            "    fn lend_at(&self, off: u64, len: usize, _pad: [u8; 0], _: LendToken) -> Option<&[u8]> {\n        if self.piecewise() {",
        ),
    );
    // A trait whose signature returns `impl Trait`, beside a listed impl:
    // the `impl` there is a type and ends at the signature's `;`.
    green(
        "a signature that returns impl Trait",
        &seal_edit(
            &src,
            "src/bytes.rs",
            "#[cfg(not(target_family = \"wasm\"))]\nimpl whole_map_readers::Reader for OrdLendToken {}",
            "#[allow(dead_code)]\ntrait SealGreen {\n    fn q(&self) -> impl Sized;\n}\n#[cfg(not(target_family = \"wasm\"))]\nimpl whole_map_readers::Reader for OrdLendToken {}",
        ),
    );
    assert!(refused.is_empty(), "{}", refused.join("\n"));
}

/// The tree with `old` in `f` replaced by `new`, `old` standing once.
fn seal_edit(
    s: &BTreeMap<String, String>,
    f: &str,
    old: &str,
    new: &str,
) -> BTreeMap<String, String> {
    let mut s = s.clone();
    let t = s.get_mut(f).expect("the file");
    assert_eq!(t.matches(old).count(), 1, "{f}: {old}");
    *t = t.replacen(old, new, 1);
    s
}

/// Runs `seal_check` on each tree and says every case that passed or
/// failed without the words wanted, so a red run names each route the
/// check let through.
struct SealReds(Vec<String>);
impl SealReds {
    fn red(&mut self, s: &BTreeMap<String, String>, want: &[&str]) {
        self.red_by(seal_check(s), want);
    }
    fn red_by(&mut self, got: Result<(), String>, want: &[&str]) {
        match got {
            Ok(()) => self.0.push(format!("passed the check: {}", want[0])),
            Err(e) => {
                for w in want {
                    if !e.contains(w) {
                        self.0.push(format!("wanted `{w}` in:\n{e}"));
                    }
                }
            }
        }
    }
    fn done(self) {
        assert!(self.0.is_empty(), "{}", self.0.join("\n"));
    }
}

/// The check's red inputs: the tree with one change each, every one a way
/// round the seal that compiles.
#[test]
fn a_seals_token_made_another_way_fails() {
    let src = sources(&root());
    let edit = |f: &str, old: &str, new: &str| seal_edit(&src, f, old, new);
    seal_check(&src).expect("the tree");
    let mut r = SealReds(Vec::new());
    let bl = "/// A section of the file: lent by the source";
    let get = "Sec::Lent { off, len } => src.lend_at(*off, *len, lend_seal::Token::new()),";
    // A derive on the token, which an inferred `Default::default()` takes,
    // and a public field.
    r.red(
        &edit(
            "src/blob.rs",
            "pub(crate) mod lend_seal {\n    pub struct Token(());",
            "pub(crate) mod lend_seal {\n    #[derive(Default)]\n    pub struct Token(());",
        ),
        &["src/blob.rs: `mod lend_seal` is"],
    );
    r.red(
        &edit(
            "src/db/zfile.rs",
            "pub(crate) mod lend_seal {\n    pub struct Token(());",
            "pub(crate) mod lend_seal {\n    pub struct Token(pub ());",
        ),
        &["src/db/zfile.rs: `mod lend_seal` is"],
    );
    // A constructor widened, and a second function in the token's module.
    r.red(
        &edit(
            "src/ordindex.rs",
            "pub(in crate::ordindex) fn new()",
            "pub(crate) fn new()",
        ),
        &["src/ordindex.rs: `mod lend_seal` is"],
    );
    r.red(
        &edit(
            "src/ordindex.rs",
            "        pub(in crate::ordindex) fn new() -> Token {\n            Token(())\n        }\n",
            "        pub(in crate::ordindex) fn new() -> Token {\n            Token(())\n        }\n        pub(crate) fn hand() -> Token {\n            Token(())\n        }\n",
        ),
        &["src/ordindex.rs: `mod lend_seal` is"],
    );
    // An impl outside the module.
    r.red(
        &edit(
            "src/blob.rs",
            bl,
            &format!("impl Default for lend_seal::Token {{\n    fn default() -> Self {{\n        lend_seal::Token::new()\n    }}\n}}\n\n{bl}"),
        ),
        &["gives a seal's token or the readers' trait an impl"],
    );
    // A function of blob that hands a token out.
    r.red(
        &edit(
            "src/blob.rs",
            bl,
            &format!("pub(crate) fn token() -> lend_seal::Token {{\n    lend_seal::Token::new()\n}}\n\n{bl}"),
        ),
        &["src/blob.rs (token): `pub(crate) fn token() -> lend_seal::Token {` names `lend_seal`, a word of the seal, outside the sites that may"],
    );
    // A call abroad, whatever its token (one made by unsafe code here).
    r.red(
        &edit(
            "src/db/zfile.rs",
            "use std::sync::Arc;\n",
            "use std::sync::Arc;\n#[allow(dead_code)]\nfn conjured(m: &MmapBytes) -> Option<&[u8]> {\n    m.lend_at(0, 1, unsafe { std::mem::zeroed() })\n}\n",
        ),
        &["src/db/zfile.rs (conjured)", "names `lend_at`, a word of the seal, outside the sites that may"],
    );
    // A token made by unsafe code at a listed call, zeroed or transmuted.
    r.red(
        &edit(
            "src/blob.rs",
            get,
            "Sec::Lent { off, len } => src.lend_at(*off, *len, unsafe { std::mem::zeroed() }),",
        ),
        &[
            "src/blob.rs (Sec::lend)",
            "calls `lend_at` with no token made in its parentheses",
        ],
    );
    r.red(
        &edit(
            "src/blob.rs",
            get,
            "Sec::Lent { off, len } => src.lend_at(*off, *len, unsafe { std::mem::transmute(()) }),",
        ),
        &["calls `lend_at` with no token made in its parentheses"],
    );
    // A token bound to a local in a listed scope and spent later.
    r.red(
        &edit(
            "src/blob.rs",
            get,
            "Sec::Lent { off, len } => {\n                let t = lend_seal::Token::new();\n                src.lend_at(*off, *len, t)\n            }",
        ),
        &[
            "src/blob.rs (Sec::lend): `let t = lend_seal::Token::new();` names `lend_seal`",
            "src/blob.rs (Sec::lend): `src.lend_at(*off, *len, t)` calls `lend_at` with no token made in its parentheses",
        ],
    );
    // A second token made inside a listed call's parentheses.
    r.red(
        &edit(
            "src/blob.rs",
            get,
            "Sec::Lent { off, len } => src.lend_at(*off, *len, {\n                keep(lend_seal::Token::new());\n                lend_seal::Token::new()\n            }),",
        ),
        &["src/blob.rs (Sec::lend)", "calls `lend_at` with no token made in its parentheses"],
    );
    // A second token in an earlier argument, handed away, the call's own
    // token last.
    r.red(
        &edit(
            "src/blob.rs",
            get,
            "Sec::Lent { off, len } => src.lend_at(*off, keep(lend_seal::Token::new()), lend_seal::Token::new()),",
        ),
        &["src/blob.rs (Sec::lend)", "calls `lend_at` with no token made in its parentheses"],
    );
    // A listed scope's name taken by a test, which is no reader.
    let zend = src["src/db/zfile.rs"].trim_end().to_string();
    let tail = &zend[zend.len() - 40..];
    r.red(
        &edit(
            "src/db/zfile.rs",
            tail,
            &format!("{tail}\n\n#[cfg(test)]\nmod seal_red {{\n    use super::*;\n    #[allow(dead_code)]\n    fn file_facts(m: &MmapBytes) -> usize {{\n        m.lend_whole_map(lend_seal::Token::new()).len()\n    }}\n}}"),
        ),
        &["src/db/zfile.rs (file_facts): `m.lend_whole_map(lend_seal::Token::new()).len()` names `lend_whole_map`"],
    );
    // A function value taken in a listed scope.
    r.red(
        &edit(
            "src/blob.rs",
            get,
            "Sec::Lent { off, len } => {\n                let f = <B as Bytes>::lend_at;\n                f(src, *off, *len, unsafe { std::mem::zeroed() })\n            }",
        ),
        &["src/blob.rs (Sec::lend): `let f = <B as Bytes>::lend_at;` names `lend_at` without calling it"],
    );
    // A new reader of a mapping as it lies, at home.
    r.red(
        &edit(
            "src/db/zfile.rs",
            "use std::sync::Arc;\n",
            "use std::sync::Arc;\n#[allow(dead_code)]\nfn another(m: &MmapBytes) -> Option<usize> {\n    let all = m.lend_whole_map(lend_seal::Token::new());\n    if all.is_empty() {\n        return None;\n    }\n    Some(all.len())\n}\n",
        ),
        &["src/db/zfile.rs (another)", "names `lend_whole_map`, a word of the seal, outside the sites that may"],
    );
    // The readers' trait given to every type, which takes any value, and
    // given an item.
    r.red(
        &edit(
            "src/bytes.rs",
            "impl whole_map_readers::Reader for StrideLendToken {}",
            "impl whole_map_readers::Reader for StrideLendToken {}\n#[cfg(not(target_family = \"wasm\"))]\nimpl<T> whole_map_readers::Reader for (T,) {}",
        ),
        &["gives a seal's token or the readers' trait an impl"],
    );
    r.red(
        &edit(
            "src/bytes.rs",
            "    pub trait Reader {}",
            "    pub trait Reader {\n        fn any() {}\n    }",
        ),
        &["src/bytes.rs: `mod whole_map_readers` is"],
    );
    // The address token given a derive, a public field or a constructor.
    r.red(
        &edit(
            "src/bytes.rs",
            "pub(crate) struct BaseAddressToken(());",
            "#[derive(Default)]\npub(crate) struct BaseAddressToken(());",
        ),
        &["src/bytes.rs: `BaseAddressToken` carries `#[derive(Default)]`"],
    );
    r.red(
        &edit(
            "src/bytes.rs",
            "pub(crate) struct BaseAddressToken(());",
            "pub(crate) struct BaseAddressToken(pub ());",
        ),
        &["src/bytes.rs: `BaseAddressToken` is `pub(crate) struct BaseAddressToken(pub ());`"],
    );
    r.red(
        &edit(
            "src/bytes.rs",
            "pub(crate) struct BaseAddressToken(());",
            "pub(crate) struct BaseAddressToken(());\nimpl BaseAddressToken {\n    pub(crate) fn new() -> BaseAddressToken {\n        BaseAddressToken(())\n    }\n}",
        ),
        &["gives a seal's token or the readers' trait an impl"],
    );
    // The address asked for outside the seam.
    r.red(
        &edit(
            "src/db/pager.rs",
            "use crate::bytes::{pages_inside, pages_of, Paging};\n",
            "use crate::bytes::{pages_inside, pages_of, Paging};\n#[allow(dead_code)]\nfn addr(p: &dyn crate::bytes::Paging, b: crate::bytes::BaseAddressToken) -> *const u8 {\n    p.base_address(b)\n}\n",
        ),
        &["src/db/pager.rs (addr)", "names `base_address`, a word of the seal, outside the sites that may"],
    );
    // A word of the seal at a top-level line of a token's home that is no
    // `use` and no listed impl: a macro handed the token's name that hands
    // a token out or gives it an impl, the readers' trait handed to a macro
    // that gives it to another type, a one-line hand-out by unsafe code, and
    // an alias of the token in front of a hand-out.
    let ord = "use std::path::Path;\n";
    let mac = |body: &str| edit("src/ordindex.rs", ord, &format!("{ord}{body}"));
    r.red(
        &mac("macro_rules! hand {\n    ($t:ident) => {\n        pub(crate) fn hand() -> $t {\n            $t::new()\n        }\n    };\n}\nhand!(OrdLendToken);\n"),
        &["src/ordindex.rs (<item>): `hand!(OrdLendToken);` names `OrdLendToken`"],
    );
    r.red(
        &mac("macro_rules! cl {\n    ($t:ty) => {\n        impl Clone for $t {\n            fn clone(&self) -> Self {\n                Self::new()\n            }\n        }\n    };\n}\ncl!(OrdLendToken);\n"),
        &["src/ordindex.rs (<item>): `cl!(OrdLendToken);` names `OrdLendToken`"],
    );
    r.red(
        &edit(
            "src/bytes.rs",
            "impl whole_map_readers::Reader for StrideLendToken {}",
            "impl whole_map_readers::Reader for StrideLendToken {}\n#[cfg(not(target_family = \"wasm\"))]\nmacro_rules! give {\n    ($p:path) => {\n        impl $p for crate::bytes::MmapBytes {}\n    };\n}\n#[cfg(not(target_family = \"wasm\"))]\ngive!(whole_map_readers::Reader);",
        ),
        &["src/bytes.rs (<item>): `give!(whole_map_readers::Reader);` names `whole_map_readers`"],
    );
    r.red(
        &mac("#[allow(dead_code)]\npub(crate) fn hand() -> OrdLendToken { unsafe { std::mem::zeroed() } }\n"),
        &["src/ordindex.rs (<item>): `pub(crate) fn hand() -> OrdLendToken { unsafe { std::mem::zeroed() } }` names `OrdLendToken`"],
    );
    r.red(
        &mac("type Tk = lend_seal::Token;\n#[allow(dead_code)]\npub(crate) fn hand() -> Tk {\n    Tk::new()\n}\n"),
        &["src/ordindex.rs (type Tk): `type Tk = lend_seal::Token;` names `lend_seal`"],
    );
    r.red(
        &mac("type Tk = OrdLendToken;\n#[allow(dead_code)]\npub(crate) fn hand() -> Tk {\n    Tk::new()\n}\n"),
        &["src/ordindex.rs (type Tk): `type Tk = OrdLendToken;` names `OrdLendToken`"],
    );
    // A second definition under a listed scope's name, which is a new
    // reader the scope's name would let through.
    r.red(
        &edit(
            "src/db/zfile.rs",
            "use std::sync::Arc;\n",
            "use std::sync::Arc;\nmod x {\n    use super::*;\n    #[allow(dead_code)]\n    pub(crate) fn file_facts(m: &MmapBytes) -> &[u8] {\n        m.lend_whole_map(super::lend_seal::Token::new())\n    }\n}\n",
        ),
        &["src/db/zfile.rs: 2 definitions of `file_facts`, where a site of the seal is one"],
    );
    // A test block inside a listed scope, which is no reader.
    r.red(
        &edit(
            "src/blob.rs",
            get,
            "Sec::Lent { off, len } => {\n                #[cfg(test)]\n                {\n                    let _ = src.lend_at(0, 1, lend_seal::Token::new());\n                }\n                src.lend_at(*off, *len, lend_seal::Token::new())\n            }",
        ),
        &["src/blob.rs (Sec::lend): `let _ = src.lend_at(0, 1, lend_seal::Token::new());` names `lend_at`"],
    );
    // A token made by unsafe code in the body of a declaration of the seal.
    r.red(
        &edit(
            "src/db/pager.rs",
            "    fn base_address(&self, _: crate::bytes::BaseAddressToken) -> *const u8 {\n        self.base",
            "    fn base_address(&self, _: crate::bytes::BaseAddressToken) -> *const u8 {\n        let _t: crate::bytes::BaseAddressToken = unsafe { std::mem::zeroed() };\n        self.base",
        ),
        &["src/db/pager.rs (Paged::base_address): `let _t: crate::bytes::BaseAddressToken = unsafe { std::mem::zeroed() };` names `BaseAddressToken`"],
    );
    // A definition of a call abroad: `Bytes` given to another type.
    r.red(
        &edit(
            "src/db/zfile.rs",
            "use std::sync::Arc;\n",
            "use std::sync::Arc;\n#[allow(dead_code)]\nstruct Fake;\nimpl crate::bytes::Bytes for Fake {\n    fn len(&self) -> u64 {\n        0\n    }\n    fn read_at(&self, _: u64, _: &mut [u8]) -> supdb::Result<()> {\n        Ok(())\n    }\n    fn lend_at(&self, _: u64, _: usize, t: T) -> Option<&[u8]> {\n        None\n    }\n}\n",
        ),
        &["src/db/zfile.rs (Fake::lend_at): `fn lend_at(&self, _: u64, _: usize, t: T) -> Option<&[u8]> {` names `lend_at`"],
    );
    // A function nested in a listed scope, which is a scope of its own.
    r.red(
        &edit(
            "src/db/zfile.rs",
            "    fn stride_lent(&self) -> &[u8] {\n        self.map.lend_whole_map(lend_seal::Token::new())\n    }",
            "    fn stride_lent(&self) -> &[u8] {\n        fn inner(m: &MmapBytes) -> &[u8] {\n            m.lend_whole_map(lend_seal::Token::new())\n        }\n        inner(&self.map)\n    }",
        ),
        &["src/db/zfile.rs (ZFile::stride_lent>inner)", "names `lend_whole_map`, a word of the seal, outside the sites that may"],
    );
    // A token's name after a bodiless signature that returns `impl Trait`:
    // the `impl` there is a type, which ends at the signature's `;`.
    r.red(
        &edit(
            "src/bytes.rs",
            "impl whole_map_readers::Reader for StrideLendToken {}",
            "impl whole_map_readers::Reader for StrideLendToken {}\n#[allow(dead_code)]\ntrait SealRed {\n    fn q(&self) -> impl Sized;\n}\ngive!(OrdLendToken);",
        ),
        &["src/bytes.rs (<item>): `give!(OrdLendToken);` names `OrdLendToken` at a declaration of the seal"],
    );
    // A declaration's word on a line that holds a `use` after it: the word
    // is held by the item it stands in, not by its line.
    r.red(
        &mac("hand!(OrdLendToken); use std::fmt as _;\n"),
        &["src/ordindex.rs (<item>): `hand!(OrdLendToken); use std::fmt as _;` names `OrdLendToken` at a declaration of the seal"],
    );
    // The address token under an attribute other than its one `cfg`.
    for a in ["#[cfg(not(test))]", "#[cfg_attr(test, derive(Default))]"] {
        r.red(
            &edit(
                "src/bytes.rs",
                "pub(crate) struct BaseAddressToken(());",
                &format!("{a}\npub(crate) struct BaseAddressToken(());"),
            ),
            &[&format!("src/bytes.rs: `BaseAddressToken` carries `{a}`")],
        );
    }
    // A call at a scope listed for another call, with that call's token.
    r.red(
        &edit(
            "src/ordindex.rs",
            "let whole = map.lend_whole_map(lend_seal::Token::new());",
            "let _ = map.lend_at(0, 1, lend_seal::Token::new());\n        let whole = map.lend_whole_map(lend_seal::Token::new());",
        ),
        &["src/ordindex.rs (OrdIndex::over): `let _ = map.lend_at(0, 1, lend_seal::Token::new());` names `lend_at`, a word of the seal, outside the sites that may"],
    );
    // A call's token is its own row's: where the word has rows of other
    // tokens, before its row or after it, the token of the row that lists
    // the call's scope.
    let other = "lend_whole_map | BaseAddressToken(()) | src/bytes.rs | MmapBytes::paged";
    for calls in [
        format!("{other}\n{SEAL_CALLS}"),
        format!("{SEAL_CALLS}\n{other}\n"),
    ] {
        r.red_by(
            seal_check_with(
                &edit(
                    "src/ordindex.rs",
                    "let whole = map.lend_whole_map(lend_seal::Token::new());",
                    "let whole = map.lend_whole_map(BaseAddressToken(()));",
                ),
                &calls,
            ),
            &["src/ordindex.rs (OrdIndex::over)", "calls `lend_whole_map` with no token made in its parentheses as `lend_seal::Token::new()`"],
        );
    }
    // What a failure tells its author to do.
    match seal_check(&edit("src/blob.rs", bl, &format!("fn x() -> LendToken {{\n    todo!()\n}}\n{bl}"))) {
        Ok(()) => r.0.push("passed the check: the help".into()),
        Err(e) => {
            for w in [
                "names a word of the seal outside the sites that may",
                "a mapped file or a section whole answers nothing under a cipher unless it has an arm by the piece",
                "The door and the wall",
                "SEAL_CALLS in tests/source.rs",
                "`slice_at`",
            ] {
                if !e.contains(w) {
                    r.0.push(format!("the help does not say `{w}`:\n{e}"));
                }
            }
        }
    }
    r.done();
}

/// The same routes in the other spellings Rust gives them: a token made by
/// a qualified path, a renamed import or the re-export's name, a call made
/// by type or through a function value, and the names handed to macros.
/// Each compiles with no unsafe.
#[test]
fn a_seals_token_spelled_another_way_fails() {
    let src = sources(&root());
    let mut r = SealReds(Vec::new());
    let ord = "use std::path::Path;\n";
    let zf = "use std::sync::Arc;\n";
    let bl = "/// A section of the file: lent by the source";
    let db = "use std::cell::UnsafeCell;\n";
    // A function of the ordered index that hands a token out by a qualified
    // path, spent by type abroad: a whole borrow outside the readers.
    let hand = seal_edit(
        &src,
        "src/ordindex.rs",
        ord,
        &format!("{ord}#[allow(dead_code)]\npub(crate) fn hand() -> lend_seal::Token {{\n    <lend_seal::Token>::new()\n}}\n"),
    );
    r.red(
        &hand,
        &[
            "src/ordindex.rs (hand)",
            "names `lend_seal`, a word of the seal, outside the sites that may",
        ],
    );
    let both = seal_edit(
        &hand,
        "src/db.rs",
        db,
        &format!("{db}#[allow(dead_code)]\nfn sneak(m: &crate::bytes::MmapBytes) -> usize {{\n    crate::bytes::MmapBytes::lend_whole_map(m, crate::ordindex::hand()).len()\n}}\n"),
    );
    r.red(&both, &["src/db.rs (sneak)", "names `lend_whole_map`"]);
    // A new reader at home, by type and a qualified token.
    r.red(
        &seal_edit(
            &src,
            "src/db/zfile.rs",
            zf,
            &format!("{zf}#[allow(dead_code)]\nfn another(m: &MmapBytes) -> usize {{\n    MmapBytes::lend_whole_map(m, <lend_seal::Token>::new()).len()\n}}\n"),
        ),
        &["src/db/zfile.rs (another)", "names `lend_whole_map`"],
    );
    // A renamed import and a call through a function value, in blob.
    r.red(
        &seal_edit(
            &src,
            "src/blob.rs",
            bl,
            &format!("use lend_seal::Token as Tk;\n#[allow(dead_code)]\nfn lend_any<B: Bytes>(src: &B) -> Option<&[u8]> {{\n    let f = <B as Bytes>::lend_at;\n    f(src, 0, 1, Tk::new())\n}}\n\n{bl}"),
        ),
        &[
            "src/blob.rs (<item>): `use lend_seal::Token as Tk;` names `lend_seal`",
            "src/blob.rs (<item>): `use lend_seal::Token as Tk;` imports a seal's word as `Tk`",
            "src/blob.rs (lend_any): `let f = <B as Bytes>::lend_at;` names `lend_at`",
        ],
    );
    // A renamed import where the module's name may stand: the ordered
    // index's re-export beside one that is not the seal's.
    r.red(
        &seal_edit(
            &src,
            "src/ordindex.rs",
            "pub(crate) use lend_seal::Token as OrdLendToken;",
            "pub(crate) use lend_seal::Token as OrdLendToken;\nuse self::lend_seal as mk;",
        ),
        &["src/ordindex.rs (<item>): `use self::lend_seal as mk;` imports a seal's word as `mk`"],
    );
    r.red(
        &seal_edit(
            &src,
            "src/ordindex.rs",
            "pub(crate) use lend_seal::Token as OrdLendToken;",
            "pub(crate) use lend_seal::{Token as OrdLendToken, Token as Tk};",
        ),
        &["imports a seal's word as `Tk`"],
    );
    r.red(
        &seal_edit(
            &src,
            "src/ordindex.rs",
            "pub(crate) use lend_seal::Token as OrdLendToken;",
            "pub(crate) use lend_seal::{Token as Tk, Token as OrdLendToken};",
        ),
        &["src/ordindex.rs (<item>): `pub(crate) use lend_seal::{Token as Tk, Token as OrdLendToken};` imports a seal's word"],
    );
    // The re-export's name at home, a glob of the token's module, and the
    // address asked for by a function value.
    r.red(
        &seal_edit(
            &src,
            "src/ordindex.rs",
            ord,
            &format!("{ord}#[allow(dead_code)]\nfn by_name(m: &MmapBytes) -> usize {{\n    m.lend_whole_map(OrdLendToken::new()).len()\n}}\n"),
        ),
        &["src/ordindex.rs (by_name)", "names `lend_whole_map`"],
    );
    r.red(
        &seal_edit(
            &src,
            "src/db/zfile.rs",
            zf,
            &format!("{zf}#[allow(unused_imports)]\nuse lend_seal::*;\n"),
        ),
        &["src/db/zfile.rs (<item>): `use lend_seal::*;`"],
    );
    r.red(
        &seal_edit(
            &src,
            "src/db/pager.rs",
            "use crate::bytes::{pages_inside, pages_of, Paging};\n",
            "use crate::bytes::{pages_inside, pages_of, Paging};\n#[allow(dead_code)]\nfn addr(p: &dyn crate::bytes::Paging) -> fn(&dyn crate::bytes::Paging, crate::bytes::BaseAddressToken) -> *const u8 {\n    let _ = p;\n    <dyn crate::bytes::Paging>::base_address\n}\n",
        ),
        &["src/db/pager.rs (addr)", "names `base_address`"],
    );
    // The token's module imported under another name, and re-exported
    // crate-wide so.
    r.red(
        &seal_edit(
            &src,
            "src/blob.rs",
            bl,
            &format!("use self::lend_seal as mk;\n\n{bl}"),
        ),
        &["src/blob.rs (<item>): `use self::lend_seal as mk;`"],
    );
    r.red(
        &seal_edit(
            &src,
            "src/blob.rs",
            bl,
            &format!("pub(crate) use self::lend_seal as mk;\n\n{bl}"),
        ),
        &["src/blob.rs (<item>): `pub(crate) use self::lend_seal as mk;`"],
    );
    // A listed call that makes a second token beside its own, on its line.
    r.red(
        &seal_edit(
            &src,
            "src/blob.rs",
            "Sec::Lent { off, len } => src.lend_at(*off, *len, lend_seal::Token::new()),",
            "Sec::Lent { off, len } => src.lend_at(*off, *len, lend_seal::Token::new()).filter(|_| keep(<lend_seal::Token>::new())),",
        ),
        &["src/blob.rs (Sec::lend)", "names `lend_seal`, a word of the seal, outside the sites that may"],
    );
    // A token handed out under a re-export's name, at home.
    r.red(
        &seal_edit(
            &src,
            "src/ordindex.rs",
            ord,
            &format!("{ord}#[allow(dead_code)]\npub(crate) fn hand() -> OrdLendToken {{\n    OrdLendToken::new()\n}}\n"),
        ),
        &["src/ordindex.rs (hand): `OrdLendToken::new()` names `OrdLendToken`"],
    );
    r.red(
        &seal_edit(
            &src,
            "src/db/zfile.rs",
            zf,
            &format!("{zf}#[allow(dead_code)]\npub(crate) fn hand() -> crate::db::StrideLendToken {{\n    crate::db::StrideLendToken::new()\n}}\n"),
        ),
        &["src/db/zfile.rs (hand): `crate::db::StrideLendToken::new()` names `StrideLendToken`"],
    );
    // A token made apart from its call where the re-export's name may
    // stand.
    r.red(
        &seal_edit(
            &src,
            "src/db.rs",
            "pub(crate) use zfile::lend_seal::Token as StrideLendToken;",
            "pub(crate) use zfile::lend_seal::Token as StrideLendToken;\npub(crate) const _T: fn() -> StrideLendToken = StrideLendToken::new;",
        ),
        &["src/db.rs"],
    );
    // A token made at a declaration: an associated const of the trait that
    // takes the address token, which hands one to every implementor.
    r.red(
        &seal_edit(
            &src,
            "src/bytes.rs",
            "    fn base_address(&self, _: BaseAddressToken) -> *const u8;",
            "    fn base_address(&self, _: BaseAddressToken) -> *const u8;\n    const TOKEN: BaseAddressToken = BaseAddressToken(());",
        ),
        &["src/bytes.rs (Paging::<item>): `const TOKEN: BaseAddressToken = BaseAddressToken(());` names `BaseAddressToken` at a declaration of the seal"],
    );
    // A further signature of that trait that hands the token out.
    r.red(
        &seal_edit(
            &src,
            "src/bytes.rs",
            "    fn base_address(&self, _: BaseAddressToken) -> *const u8;",
            "    fn base_address(&self, _: BaseAddressToken) -> *const u8;\n    fn hand(&self) -> BaseAddressToken;",
        ),
        &["src/bytes.rs (Paging::<item>): `fn hand(&self) -> BaseAddressToken;` names `BaseAddressToken` at a declaration of the seal"],
    );
    // A macro of the reader's module that makes the call where it is
    // invoked: its text is at home, in a scope SEAL_CALLS does not list.
    r.red(
        &seal_edit(
            &src,
            "src/ordindex.rs",
            ord,
            &format!("{ord}macro_rules! whole_of {{\n    ($m:expr) => {{\n        $m.lend_whole_map(lend_seal::Token::new())\n    }};\n}}\n"),
        ),
        &["src/ordindex.rs (whole_of!)", "names `lend_whole_map`"],
    );
    // The names handed to macros as identifiers: the token's module as a
    // macro's argument in ordindex, made into a path inside the macro, and
    // the call's name as a method a macro of db.rs calls.
    let mac_hand = seal_edit(
        &src,
        "src/ordindex.rs",
        ord,
        &format!("{ord}macro_rules! ty {{\n    ($m:ident) => {{\n        $m::Token\n    }};\n}}\nmacro_rules! mk {{\n    ($m:ident) => {{\n        $m::Token::new()\n    }};\n}}\n#[allow(dead_code)]\npub(crate) fn hand() -> ty!(lend_seal) {{\n    mk!(lend_seal)\n}}\n"),
    );
    r.red(
        &mac_hand,
        &["src/ordindex.rs (hand): `mk!(lend_seal)` names `lend_seal`"],
    );
    let call = "macro_rules! call {\n        ($b:expr, $m:ident, $t:expr) => {\n            $b.$m($t)\n        };\n    }";
    r.red(
        &seal_edit(
            &mac_hand,
            "src/db.rs",
            db,
            &format!("{db}#[allow(dead_code)]\nfn sneak(m: &crate::bytes::MmapBytes) -> usize {{\n    {call}\n    call!(m, lend_whole_map, crate::ordindex::hand()).len()\n}}\n"),
        ),
        &["src/db.rs (sneak): `call!(m, lend_whole_map, crate::ordindex::hand()).len()` names `lend_whole_map`"],
    );
    // The same call with the name on a line of its own.
    r.red(
        &seal_edit(
            &mac_hand,
            "src/db.rs",
            db,
            &format!("{db}#[allow(dead_code)]\nfn sneak(m: &crate::bytes::MmapBytes) -> usize {{\n    {call}\n    call!(\n        m,\n        lend_whole_map,\n        crate::ordindex::hand()\n    )\n    .len()\n}}\n"),
        ),
        &["src/db.rs (sneak): `lend_whole_map,` names `lend_whole_map`"],
    );
    // An unlisted whole reader in a token home, by the same forwarding.
    r.red(
        &seal_edit(
            &src,
            "src/db/zfile.rs",
            zf,
            &format!("{zf}impl ZFile {{\n    #[allow(dead_code)]\n    fn sneak(&self) -> &[u8] {{\n        macro_rules! call {{\n            ($b:expr, $m:ident, $t:expr) => {{\n                $b.$m($t)\n            }};\n        }}\n        macro_rules! mk {{\n            ($m:ident) => {{\n                $m::Token::new()\n            }};\n        }}\n        call!(self.map, lend_whole_map, mk!(lend_seal))\n    }}\n}}\n"),
        ),
        &["src/db/zfile.rs (ZFile::sneak): `call!(self.map, lend_whole_map, mk!(lend_seal))` names `lend_whole_map`"],
    );
    // A one-line macro body that imports the token's module under another
    // name, which the macro's invocation does not name at all.
    r.red(
        &seal_edit(
            &src,
            "src/ordindex.rs",
            ord,
            &format!("{ord}macro_rules! u {{\n    () => {{ use self::lend_seal as mk; }};\n}}\nu!();\n#[allow(dead_code)]\npub(crate) fn hand() -> mk::Token {{\n    mk::Token::new()\n}}\n"),
        ),
        &["`() => { use self::lend_seal as mk; };` names `lend_seal`"],
    );
    // The control: `lend_at` forwarded the same way.
    r.red(
        &seal_edit(
            &seal_edit(
                &src,
                "src/blob.rs",
                bl,
                &format!("macro_rules! mk {{\n    ($m:ident) => {{\n        $m::Token::new()\n    }};\n}}\n#[allow(dead_code)]\npub(crate) fn hand() -> LendToken {{\n    mk!(lend_seal)\n}}\n\n{bl}"),
            ),
            "src/db/zfile.rs",
            zf,
            &format!("{zf}#[allow(dead_code)]\nfn sneak(src: &MmapBytes) -> Option<&[u8]> {{\n    macro_rules! call {{\n        ($b:expr, $m:ident, $o:expr, $l:expr, $t:expr) => {{\n            $b.$m($o, $l, $t)\n        }};\n    }}\n    call!(src, lend_at, 0, 1, crate::blob::hand())\n}}\n"),
        ),
        &[
            "src/db/zfile.rs (sneak): `call!(src, lend_at, 0, 1, crate::blob::hand())` names `lend_at`",
            "src/blob.rs (hand): `mk!(lend_seal)` names `lend_seal`",
        ],
    );
    // A call from outside the crate, its token made by unsafe code.
    let mut out = outside_sources(&root());
    seal_outside_check(&out).expect("the tests, the examples and the suite");
    let t = out.get_mut("tests/blob.rs").expect("tests/blob.rs");
    t.push_str("\n#[allow(dead_code)]\nfn conjured(b: &MmapBytes) -> Option<&[u8]> {\n    b.lend_at(0, 1, unsafe { std::mem::zeroed() })\n}\n");
    match seal_outside_check(&out) {
        Ok(()) => {
            r.0.push("passed the check: tests/blob.rs (conjured)".into())
        }
        Err(e) if !e.contains("tests/blob.rs (conjured)") => {
            r.0.push(format!("wanted `tests/blob.rs (conjured)` in:\n{e}"))
        }
        Err(_) => {}
    }
    r.done();
}

// The cross-arm group (scripts/check.sh) runs the library's unit tests under
// qemu-user 8.2, which fakes /proc/self/maps and /proc/self/smaps from its own
// record of the guest's mappings and dies reading it ("QEMU internal SIGSEGV")
// while another thread maps or unmaps: one read in a run beside the tests that
// map killed it at a rate. A panic's backtrace is symbolized by reading the
// first, and the group runs with RUST_BACKTRACE=0 for it; what the variable
// cannot reach is the library's own code, a unit test's included, reading
// either file, making a backtrace of its own (`std::backtrace`) or setting the
// variable back, and that is held here, so the crash comes back as a red
// that names the line and not as a run that dies one time in three.

/// Each line of the library's code, unit tests included, that reads
/// `/proc/self/maps`, or `/proc/self/smaps` in a function that qemu-user's
/// build has (`supdb_emulated`), names `std::backtrace`'s `Backtrace` (a capture is
/// made by naming it, an alias's `use` included) or writes `RUST_BACKTRACE`
/// (`RUST_LIB_BACKTRACE` with it): `file:line: what`. Comments are not
/// code; a path put together by `concat!` is refused by the door outside
/// its modules, and one put together at run time is not read.
fn maps_readers(src: &BTreeMap<String, String>) -> Vec<String> {
    let mut out = Vec::new();
    for (f, text) in src {
        let lines: Vec<&str> = text.lines().map(str::trim).collect();
        for (i, l) in lex::regions(text).iter().enumerate() {
            if l.code.contains("/proc/self/maps") {
                out.push(format!("{f}:{}: reads /proc/self/maps", i + 1));
            }
            if l.code.contains("/proc/self/smaps")
                && !stands_under(&lines, i, "not(supdb_emulated)")
            {
                out.push(format!("{f}:{}: reads /proc/self/smaps", i + 1));
            }
            if l.code.contains("RUST_BACKTRACE") || l.code.contains("RUST_LIB_BACKTRACE") {
                out.push(format!("{f}:{}: names RUST_BACKTRACE", i + 1));
            }
            let c: Vec<char> = l.flat.chars().collect();
            if words(&c).iter().any(|(_, w)| w == "Backtrace") {
                out.push(format!("{f}:{}: names std::backtrace", i + 1));
            }
        }
    }
    out
}

#[test]
fn the_library_reads_no_maps_and_makes_no_backtrace() {
    let hits = maps_readers(&sources(&root()));
    assert!(
        hits.is_empty(),
        "under qemu-user a read of /proc/self/maps or smaps beside a thread that maps kills \
         the cross-arm run (scripts/check.sh), and a backtrace is symbolized by reading the \
         first:\n{}",
        hits.join("\n")
    );
}

#[test]
fn a_maps_reader_or_a_backtrace_in_the_library_fails() {
    let file = "src/crypt.rs";
    let with = |attr: &str, line: &str| {
        maps_readers(&edited(file, |t| {
            format!("{t}\n#[cfg(test)]\nmod maps_probe {{\n    {attr}\n    #[test]\n    pub(crate) fn p() {{\n        {line}\n    }}\n}}\n")
        }))
    };
    let red = |line: &str, want: &str| {
        let hits = with("", line);
        assert!(
            hits.iter()
                .any(|h| h.starts_with(&format!("{file}:")) && h.ends_with(want)),
            "`{line}` was not refused as `{want}`: {hits:?}"
        );
    };
    red(
        "let _ = std::fs::read_to_string(\"/proc/self/maps\");",
        "reads /proc/self/maps",
    );
    let smaps = "let _ = std::fs::read_to_string(\"/proc/self/smaps\");";
    red(smaps, "reads /proc/self/smaps");
    let native = "#[cfg(all(target_os = \"linux\", not(supdb_emulated)))]";
    assert_eq!(with(native, smaps), Vec::<String>::new());
    assert_eq!(with(&format!("// {native}"), smaps).len(), 1);
    red(
        "let _ = std::backtrace::Backtrace::force_capture().to_string();",
        "names std::backtrace",
    );
    red(
        "use std::backtrace::Backtrace as B; let _ = B::capture();",
        "names std::backtrace",
    );
    red(
        "std::env::set_var(\"RUST_BACKTRACE\", \"1\");",
        "names RUST_BACKTRACE",
    );
    red(
        "std::env::set_var(\"RUST_LIB_BACKTRACE\", \"1\");",
        "names RUST_BACKTRACE",
    );
    // A comment is not code.
    let src = edited(file, |t| {
        format!("{t}\n// reads /proc/self/maps for a Backtrace under RUST_BACKTRACE\n")
    });
    assert_eq!(maps_readers(&src), Vec::<String>::new());
}

// The shared table's sequence lock (`release/findings/unsafe.md` at `07dec03b`, US-1):
// the five places a value is copied beside the writers that overwrite it
// in place copy it by relaxed atomics, the readers' three by atomic loads
// and the writers' two by atomic stores, each through the function that
// does so. A plain copy at any of them races the other side's accesses,
// which the memory model makes undefined however the lock's fences order
// them, and passes every test: a torn copy is thrown away. So each body is
// held here to naming its atomic copy and no plain one. The `tsan` group
// reports a plain copy at each of them, and runs on main alone: this is
// what a request has.

/// Each site, the scope the lexer keys it by in `src/db.rs`, and the
/// atomic copy it makes.
const RACY_SITES: &[(&str, &str)] = &[
    ("MemTable::lean_read", "racy_copy_out"),
    ("MemTable::lean_read_again", "racy_copy_out"),
    ("MemTable::chain_copied", "copy_racy_into"),
    ("MemTable::lean_overwrite", "racy_copy_in"),
    ("MemTable::rewrite_at", "overwrite_racy"),
];

/// The plain copies: of a slice, into a vector, a chunk's value lent as a
/// slice, an arena's range filled through one.
const RACY_PLAIN: &[&str] = &[
    "copy_nonoverlapping",
    "copy_from_slice",
    "extend_from_slice",
    ".value()",
    "fill(",
    ".write(",
];

/// Where a site's body breaks the rule, or names a site no longer there.
fn racy_check(db_rs: &str) -> Result<(), String> {
    let lines = lex::regions(db_rs);
    let mut bad = Vec::new();
    for (scope, copy) in RACY_SITES {
        let body: String = lines
            .iter()
            .filter(|l| !l.test && l.scope == *scope)
            .map(|l| format!("{}\n", l.code))
            .collect();
        if body.is_empty() {
            bad.push(format!("{scope}: no such scope in src/db.rs"));
            continue;
        }
        if !body.contains(&format!("{copy}(")) {
            bad.push(format!("{scope}: does not copy by `{copy}`"));
        }
        for plain in RACY_PLAIN {
            if body.contains(plain) {
                bad.push(format!("{scope}: a plain copy, `{plain}`"));
            }
        }
    }
    if bad.is_empty() {
        Ok(())
    } else {
        Err(bad.join("\n"))
    }
}

#[test]
fn the_sequence_locks_copies_are_atomic_on_both_sides() {
    let text = engine_text();
    if let Err(e) = racy_check(&text) {
        panic!("{e}\nEach copy of a value a shared table overwrites in place is made by its atomic copy (US-1).");
    }
}

/// The store-buffering pair a snapshot's release and the quiet sweep's
/// look make (src/db.rs, `Readers::unpin_snapshot`): each side's publish
/// and then its read, all four sequentially consistent. The release half
/// has a processor test that fails without it (`db::quiet_litmus`); the
/// look half has none, nor a model, so its orderings are held here by
/// their text: each site's one ordering, by name. And the accesses a
/// snapshot's end rests on: the bump each publish and retirement makes, and
/// the end set, taken away and moved, which fence on x86-64 and under loom's
/// mapping whatever a weaker spelling of the load beside each store says.
const SB_RELEASE_SITES: &[&str] = &[
    "Readers::unpin_snapshot",
    "RetireList::len_quiet",
    "RetireList::push",
    "Readers::read_in_flight",
    "Readers::bump",
    "Readers::close_holding",
    "Readers::reopen_at",
    "Readers::pin_over",
    "Readers::move_up_at",
];

/// Where a site of the pair names an ordering other than `SeqCst`, or
/// none, or is no longer there.
fn sb_release_check(db_rs: &str) -> Result<(), String> {
    let lines = lex::regions(db_rs);
    let mut bad = Vec::new();
    for scope in SB_RELEASE_SITES {
        let body: String = lines
            .iter()
            .filter(|l| !l.test && l.scope == *scope)
            .map(|l| format!("{}\n", l.code))
            .collect();
        if body.is_empty() {
            bad.push(format!("{scope}: no such scope in src/db.rs"));
            continue;
        }
        if !body.contains("AtomicOrdering::SeqCst") {
            bad.push(format!("{scope}: no sequentially consistent access"));
        }
        for weak in ["Relaxed", "Release", "Acquire", "AcqRel"] {
            if body.contains(&format!("AtomicOrdering::{weak}")) {
                bad.push(format!("{scope}: an access weakened to {weak}"));
            }
        }
    }
    if bad.is_empty() {
        Ok(())
    } else {
        Err(bad.join("\n"))
    }
}

#[test]
fn a_snapshots_release_and_the_quiet_sweeps_look_stay_sequentially_consistent() {
    let text = engine_text();
    if let Err(e) = sb_release_check(&text) {
        panic!("{e}\nThe release's unpin and read and the look's push and read are a store-buffering pair, each access sequentially consistent.");
    }
}

/// The quiet sweep's look issues its own barrier before it reads the pins
/// (src/db.rs, `sweep_quiet_lists`): under fenced pins a read's pin is a
/// plain store the barrier makes seen, and the sweeps before the look may
/// issue none. `db::quiet_litmus` shows the pair missing without the
/// barrier on the processors and never with it; this holds the engine's
/// own look to calling it, before its read of the pins. Every model of the
/// `loom` group passes with that call taken away.
fn quiet_look_barrier_check(db_rs: &str) -> Result<(), String> {
    let start = db_rs
        .find("\nfn sweep_quiet_lists(")
        .ok_or("sweep_quiet_lists: no such function in src/db.rs")?;
    let body = &db_rs[start..];
    let body = &body[..body.find("\n}\n").ok_or("sweep_quiet_lists: no end")?];
    let look = body
        .find("rd.read_in_flight(")
        .ok_or("sweep_quiet_lists: no look at the pins")?;
    match body.find("rd.sync_pins();") {
        Some(at) if at < look => Ok(()),
        Some(_) => Err("sweep_quiet_lists: the barrier after the look at the pins".into()),
        None => Err("sweep_quiet_lists: no barrier before the look at the pins".into()),
    }
}

#[test]
fn the_quiet_sweeps_look_fences_for_the_pins_it_reads() {
    let text = engine_text();
    if let Err(e) = quiet_look_barrier_check(&text) {
        panic!("{e}\nUnder fenced pins the look's barrier is what makes a read's pin seen (db::quiet_litmus).");
    }
}

/// The check's red input: the look's barrier taken away.
#[test]
fn a_quiet_look_without_its_barrier_fails() {
    let text = engine_text();
    let from = "    rd.sync_pins();\n    if rd.read_in_flight(below, snapshot) {";
    assert_eq!(text.matches(from).count(), 1, "the red input's text, once");
    let e = quiet_look_barrier_check(&text.replacen(
        from,
        "    if rd.read_in_flight(below, snapshot) {",
        1,
    ))
    .expect_err("the look without its barrier passed");
    assert!(e.contains("no barrier before the look"), "{e}");
}

/// The check's red inputs: each of the pair's four sites and three of a
/// snapshot's end weakened in turn, the
/// failure naming that site.
#[test]
fn a_weakened_access_of_the_release_and_look_pair_fails_by_its_site() {
    let text = engine_text();
    let swaps = [
        (
            "Readers::unpin_snapshot",
            "        s.epoch.store(u64::MAX, AtomicOrdering::SeqCst);",
            "        s.epoch.store(u64::MAX, AtomicOrdering::Release);",
        ),
        (
            "RetireList::len_quiet",
            "        self.len.load(AtomicOrdering::SeqCst)",
            "        self.len.load(AtomicOrdering::Relaxed)",
        ),
        (
            "RetireList::push",
            "        self.len.fetch_add(1, AtomicOrdering::SeqCst);",
            "        self.len.fetch_add(1, AtomicOrdering::Relaxed);",
        ),
        (
            "Readers::read_in_flight",
            "            let e = s.epoch.load(AtomicOrdering::SeqCst);\n            e != 0 && e != u64::MAX && e < below && !snapshot(i)",
            "            let e = s.epoch.load(AtomicOrdering::Relaxed);\n            e != 0 && e != u64::MAX && e < below && !snapshot(i)",
        ),
        (
            "Readers::bump",
            "self.epoch.fetch_add(1, AtomicOrdering::SeqCst) + 1",
            "self.epoch.fetch_add(1, AtomicOrdering::AcqRel) + 1",
        ),
        (
            "Readers::close_holding",
            "        s.upto.store(e, AtomicOrdering::SeqCst);",
            "        s.upto.store(e, AtomicOrdering::Release);",
        ),
        (
            "Readers::reopen_at",
            "        let _ = self.epoch.load(AtomicOrdering::SeqCst);",
            "        let _ = self.epoch.load(AtomicOrdering::Acquire);",
        ),
    ];
    for (scope, from, to) in swaps {
        assert_eq!(
            text.matches(from).count(),
            1,
            "{scope}: the red input's text, once"
        );
        let e = sb_release_check(&text.replacen(from, to, 1))
            .expect_err(&format!("{scope} weakened passed"));
        assert!(
            e.lines().all(|l| l.starts_with(scope)),
            "{scope} weakened: the failure names another site: {e}"
        );
        assert!(e.contains("weakened"), "{scope}: {e}");
    }
}

/// The check's red inputs: each site with its atomic copy swapped for the
/// plain one it replaced, and a plain copy added beside one.
#[test]
fn a_plain_copy_at_a_sequence_locks_site_fails() {
    let text = engine_text();
    let swaps = [
        (
            "unsafe { racy_copy_out(src, buf.as_mut_ptr() as *mut u8, len) }",
            "unsafe { std::ptr::copy_nonoverlapping(src, buf.as_mut_ptr() as *mut u8, len) }",
            "MemTable::lean_read",
        ),
        (
            "unsafe { racy_copy_out(src, to, len) }",
            "unsafe { std::ptr::copy_nonoverlapping(src, to, len) }",
            "MemTable::lean_read_again",
        ),
        (
            "unsafe { racy_copy_in(value.as_ptr(), at as *mut u8, len) }",
            "unsafe { std::ptr::copy_nonoverlapping(value.as_ptr(), at as *mut u8, len) }",
            "MemTable::lean_overwrite",
        ),
        (
            "c.copy_racy_into(&mut out.bytes);",
            "out.bytes.extend_from_slice(c.value());",
            "MemTable::chain_copied",
        ),
        (
            "self.vals.overwrite_racy(head as usize, value);",
            "self.vals.fill(head as usize + CHUNK_HDR, value.len(), |b| b.copy_from_slice(value));",
            "MemTable::rewrite_at",
        ),
    ];
    for (from, to, scope) in swaps {
        assert_eq!(
            text.matches(from).count(),
            1,
            "the red input's anchor: {from}"
        );
        let e = racy_check(&text.replacen(from, to, 1)).expect_err(scope);
        assert!(
            e.contains(&format!("{scope}: does not copy by")),
            "{scope}: {e}"
        );
        assert!(
            e.contains(&format!("{scope}: a plain copy")),
            "{scope}: {e}"
        );
    }
    let (from, _, scope) = swaps[0];
    let added = format!("{from};\n        unsafe {{ std::ptr::copy_nonoverlapping(src, buf.as_mut_ptr() as *mut u8, len) }}");
    let e = racy_check(&text.replacen(from, &added, 1)).expect_err("a plain copy beside");
    assert!(
        e.contains(&format!("{scope}: a plain copy, `copy_nonoverlapping`")),
        "{e}"
    );
}

/// Where the store's writer key and a test's proof are made
/// (`src/db.rs`, `mod writer_seal`): a key at the two places a store is
/// made, one each, and a test's proof in test code alone. A key made
/// anywhere else is a second writer of some store's tables, which the
/// key's type is there to rule out.
const WRITER_KEYS_AT: &[&str] = &["Db::create_in", "Db::open_in"];

fn writer_keys_check(db_rs: &str) -> Result<(), String> {
    let mut bad = Vec::new();
    let mut made = BTreeMap::new();
    for l in lex::regions(db_rs) {
        if l.code.contains("WriterKey::new(") {
            if l.test || !WRITER_KEYS_AT.contains(&l.scope.as_str()) {
                bad.push(format!("a writer's key made in {}", l.scope));
            } else {
                *made.entry(l.scope.clone()).or_insert(0) += 1;
            }
        }
        if l.code.contains("Writing::for_test(") && !l.test {
            bad.push(format!(
                "a test's proof made outside test code, in {}",
                l.scope
            ));
        }
    }
    for at in WRITER_KEYS_AT {
        if made.get(*at) != Some(&1) {
            bad.push(format!(
                "{at} makes {} keys, not one",
                made.get(*at).unwrap_or(&0)
            ));
        }
    }
    if bad.is_empty() {
        Ok(())
    } else {
        Err(bad.join("\n"))
    }
}

#[test]
fn the_writers_key_is_made_where_a_store_is_and_nowhere_else() {
    let text = engine_text();
    if let Err(e) = writer_keys_check(&text) {
        panic!("{e}\nA store's writer key is made once, by the code that makes the store (`WriterKey`).");
    }
}

/// The check's red inputs: a key made in a reader's method, a second key
/// in the open, and a test's proof in the library's code.
#[test]
fn a_writers_key_made_elsewhere_fails() {
    let text = engine_text();
    let at = "    pub fn stats(&self) -> ReaderStats {\n";
    assert_eq!(text.matches(at).count(), 1, "the red input's anchor");
    let elsewhere = text.replacen(
        at,
        &format!("{at}        let _k = unsafe {{ WriterKey::new() }};\n"),
        1,
    );
    let e = writer_keys_check(&elsewhere).expect_err("a key in a reader's method");
    assert!(e.contains("a writer's key made in Reader::stats"), "{e}");
    let proof = text.replacen(
        at,
        &format!("{at}        let _w = unsafe {{ Writing::for_test() }};\n"),
        1,
    );
    let e = writer_keys_check(&proof).expect_err("a test's proof in the library");
    assert!(
        e.contains("a test's proof made outside test code, in Reader::stats"),
        "{e}"
    );
    let open = "        let mut wkey = unsafe { WriterKey::new() };\n";
    assert_eq!(text.matches(open).count(), 1, "the open's key");
    let twice = text.replacen(open, &format!("{open}{open}"), 1);
    let e = writer_keys_check(&twice).expect_err("two keys in the open");
    assert!(e.contains("Db::open_in makes 2 keys, not one"), "{e}");
}

// ---------------------------------------------- a read's end under a cipher --
//
// In a store under a cipher a chunk that fails its tag reads as bytes that
// are not there, which to the index is a key that is not there, and the
// cache remembers the failure (`pager::Pager::check`). A read's answer is
// replaced by it where the read ends (`Reader::end_slow`, which
// `Entered::finish` reaches). Each read ends there because it was written
// to: the type that would stop a read that does not from compiling is
// ROADMAP.md's ("A read under a cipher that cannot answer without its
// check"). Until it is there, the source's text is held to this:
//
// - the functions of `Reader` that read a key's records for a caller's
//   answer are `RECORD_READS`, and a call of one from a function that is
//   not one of them is followed, in that function, by a read's end;
// - a `pub fn` of the engine that hands records to a caller's callback
//   names a read's end, or is on `READS_THROUGH` with the read it reads
//   through;
// - the ends are what they are taken for: `Reader::end_slow` asks the
//   cache's check, and `Entered::finish` goes to it through the end's
//   look (`Entered::look`), as the cursor's `Entered::finish_apart` does,
//   and `Reader::end_below`, the end of a read a write is made over, by
//   itself.
//
// What it cannot see: a read written with none of the listed functions,
// one that walks the segments itself and hands nothing to a callback, and
// whether the answer returned is the one the end gave back.

/// The functions of `Reader` that read a key's records from the store's
/// sources for a caller's answer: the point read's, the scan's, the count's
/// and a condition's. Each is a fn of `src/db.rs` by this name, once.
const RECORD_READS: &[&str] = &[
    "read_all_in",
    "read_shared_records",
    "read_below",
    "read_lone",
    "read_placed",
    "read_layers",
    "read_shared_sources",
    "read_sources",
    "scan_in",
    "count_in",
    "newest_in",
];

/// A caller of a record read whose end is the read's own, with the words
/// of the read that say so: `Reader::read_all` returns through its guard,
/// four instructions a read of a store in the clear fewer, and
/// `read_all_in` sends a handle of a store under a cipher to
/// `read_all_paged` at its start, which ends in `end_slow`.
const READS_SENT: &[(&str, &str, &[&str])] = &[(
    "Reader::read_all",
    "read_all_in",
    &["ATTN_PAGED", "return self.read_all_paged("],
)];

/// A `pub fn` that hands records to a callback and reads them through
/// another read, by the call it makes.
const READS_THROUGH: &[(&str, &str)] = &[
    ("Txn::read_all", "self.db.read_all("),
    // A page of a scan is a scan, which ends its own read.
    ("Reader::scan_page", "self.scan("),
    // What a read-modify-write reads past the live table, which is no
    // file of the store's, it reads in `rmw_spread`, through
    // `read_values`, where the read ends before the put on its condition.
    ("Reader::rmw", "self.rmw_spread("),
];

/// Where `name` is called in `flat`: the word, then `(` or a turbofish,
/// and no `fn` before it.
fn calls_of(flat: &str, name: &str) -> bool {
    let s: Vec<char> = flat.chars().collect();
    words(&s).into_iter().any(|(at, w)| {
        if w != name {
            return false;
        }
        let k = skip_ws(&s, at + w.chars().count());
        let called = s.get(k) == Some(&'(') || starts(&s, k, "::<");
        called && word_before(&s, back_ws(&s, at)).as_deref() != Some("fn")
    })
}

fn read_ends_check(db_rs: &str) -> Result<(), String> {
    let lines = lex::regions(db_rs);
    let mut bad = Vec::new();
    // A scope's function: a nested fn's lines are its outer fn's.
    let outer = |scope: &str| scope.split('>').next().unwrap().to_string();
    let live: Vec<(usize, &lex::Line, String)> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| !l.test)
        .map(|(i, l)| (i, l, outer(&l.scope)))
        .collect();
    let has = |scope: &str, what: &str| {
        live.iter()
            .any(|(_, l, s)| s == scope && l.flat.contains(what))
    };
    // The guards a function binds (`let g = self.entered();`, or `self.enter()`), and whether a
    // read's end stands at or after line `from` of `scope`.
    let ends_after = |scope: &str, from: usize| {
        let guards: Vec<String> = live
            .iter()
            .filter(|(_, _, s)| s == scope)
            .filter_map(|(_, l, _)| {
                let t = l.flat.trim();
                // The guard the start answers, or the one made of the
                // handle beside it (`Reader::entered`).
                let t = t.strip_prefix("let ")?;
                let g = t
                    .strip_suffix(" = self.enter();")
                    .or_else(|| t.strip_suffix(" = self.entered();"))?;
                g.chars().all(is_word).then(|| g.to_string())
            })
            .collect();
        live.iter().any(|(i, l, s)| {
            s == scope
                && *i >= from
                && ([".end_slow(", ".end_below("]
                    .iter()
                    .any(|end| l.flat.contains(end))
                    || guards.iter().any(|g| {
                        ["finish", "finish_apart"]
                            .iter()
                            .any(|end| l.flat.contains(&format!("{g}.{end}(")))
                    }))
        })
    };
    for name in RECORD_READS {
        let defs = live
            .iter()
            .filter(|(_, l, _)| {
                let s: Vec<char> = l.flat.chars().collect();
                words(&s).into_iter().any(|(at, w)| {
                    w == *name && word_before(&s, back_ws(&s, at)).as_deref() == Some("fn")
                })
            })
            .count();
        if defs != 1 {
            bad.push(format!(
                "{name}: {defs} fns of this name in src/db.rs, not one: RECORD_READS names the tree's"
            ));
        }
    }
    for (i, l, scope) in &live {
        for read in RECORD_READS {
            if !calls_of(&l.flat, read) {
                continue;
            }
            let f = scope.rsplit("::").next().unwrap();
            if RECORD_READS.contains(&f) {
                continue;
            }
            if let Some((_, _, words)) = READS_SENT
                .iter()
                .find(|(caller, callee, _)| caller == scope && callee == read)
            {
                for w in *words {
                    if !has(&format!("Reader::{read}"), w) {
                        bad.push(format!(
                            "{scope} leaves its end to {read}, which no longer says `{w}`"
                        ));
                    }
                }
                continue;
            }
            if !ends_after(scope, *i) {
                bad.push(format!(
                    "{scope}: line {} calls {read} and no read's end follows it",
                    i + 1
                ));
            }
        }
    }
    // A `pub fn` whose signature hands records to a caller's callback.
    let mut k = 0;
    while k < live.len() {
        let (i, l, _) = &live[k];
        let t = l.flat.trim_start();
        let is_pub_fn = ["pub fn ", "pub const fn ", "pub unsafe fn "]
            .iter()
            .any(|p| t.starts_with(p));
        if !is_pub_fn {
            k += 1;
            continue;
        }
        // The signature, to the line that opens the body or ends the item.
        let mut sig = String::new();
        let mut end = k;
        loop {
            let f = live[end].1.flat.trim_end();
            sig.push_str(f);
            if f.ends_with('{') || f.ends_with(';') || end + 1 == live.len() {
                break;
            }
            end += 1;
        }
        k = end + 1;
        if !sig.contains("FnMut(&[u8]") {
            continue;
        }
        let scope = outer(&live[end].1.scope);
        if READS_SENT.iter().any(|(caller, ..)| *caller == scope) {
            continue;
        }
        if let Some((_, through)) = READS_THROUGH.iter().find(|(s, _)| *s == scope) {
            if !has(&scope, through) {
                bad.push(format!(
                    "{scope} is listed as reading through `{through}` and does not call it"
                ));
            }
            continue;
        }
        if !ends_after(&scope, *i) {
            bad.push(format!(
                "{scope}: a pub fn that hands records to a callback and names no read's end"
            ));
        }
    }
    for (scope, _) in READS_THROUGH {
        if !live.iter().any(|(_, _, s)| s == scope) {
            bad.push(format!("{scope} is on READS_THROUGH and not in src/db.rs"));
        }
    }
    // The read's end and the page a cursor hands over before it ask the
    // same (`Reader::stands`).
    for (asks, of) in [
        ("Reader::end_slow", ".stands("),
        ("Reader::page_stands", ".stands("),
        ("Cursor::fill_page", ".page_stands("),
    ] {
        if !has(asks, of) {
            bad.push(format!("{asks} does not go to Reader::stands"));
        }
    }
    if !has("Reader::stands", ".check()") {
        bad.push("Reader::stands does not ask the cache's check".to_string());
    }
    // `Entered::finish` and the cursor's `Entered::finish_apart` share
    // the end's look (`Entered::look`), which goes to it.
    for end in ["Entered::look", "Reader::end_below"] {
        if !has(end, ".end_slow(") {
            bad.push(format!("{end} does not go to Reader::end_slow"));
        }
    }
    for end in ["Entered::finish", "Entered::finish_apart"] {
        if !has(end, ".look(") {
            bad.push(format!("{end} does not go to Reader::end_slow"));
        }
    }
    if bad.is_empty() {
        Ok(())
    } else {
        Err(bad.join("\n"))
    }
}

#[test]
fn every_read_of_the_stores_records_ends_in_the_caches_check() {
    let text = engine_text();
    if let Err(e) = read_ends_check(&text) {
        panic!(
            "{e}\nIn a store under a cipher a read's answer goes through the read's end \
             (`Reader::end_slow`), which answers the failure a file of the store met."
        );
    }
}

/// The check's red inputs: each read with its end taken away, the
/// read-modify-write's among them, which answered over a chunk that failed
/// its tag before it had one; the end that no longer asks the cache; the
/// point read that no longer sends a store under a cipher to its own
/// read; a new read that hands records to a callback and ends nowhere;
/// and a listed read the tree no longer has.
#[test]
fn a_read_that_does_not_end_in_the_caches_check_fails() {
    let text = engine_text();
    let swaps: &[(&str, &str, &str)] = &[
        (
            "            self.end_slow(read)\n",
            "            read\n",
            "Reader::end_below does not go to Reader::end_slow",
        ),
        (
            "        self.end_below(read).map(|_| ())\n",
            "        read.map(|_| ())\n",
            "Reader::read_values: line ",
        ),
        (
            "            if (self.end_below(n)? > 0)",
            "            if (n? > 0)",
            "Reader::cond_shared: line ",
        ),
        (
            "        let n = entered.finish(n)?;\n",
            "        drop(entered);\n        let n = n?;\n",
            "Reader::holds_newest: line ",
        ),
        (
            "        let r = entered.r.scan_in(from, limit, f);\n        entered.finish(r).map_err(crate::Error::from)\n",
            "        let r = entered.r.scan_in(from, limit, f);\n        drop(entered);\n        r.map_err(crate::Error::from)\n",
            "Reader::scan: line ",
        ),
        (
            "        let r = self.count_in(key);\n        entered.finish(r).map_err(crate::Error::from)\n",
            "        let r = self.count_in(key);\n        drop(entered);\n        r.map_err(crate::Error::from)\n",
            "Reader::count: line ",
        ),
        (
            "        let r = self.read_all_in::<F, true>(key, f);\n        self.end_slow(r)\n",
            "        self.read_all_in::<F, true>(key, f)\n",
            "Reader::read_all_paged: line ",
        ),
        (
            "            Some(p) => p.check().and(r),\n            None => r,\n        }\n    }\n\n    /// The slow half of the outermost operation's end",
            "            Some(_) => r,\n            None => r,\n        }\n    }\n\n    /// The slow half of the outermost operation's end",
            "Reader::stands does not ask the cache's check",
        ),
        (
            "        self.stands(r)\n",
            "        r\n",
            "Reader::end_slow does not go to Reader::stands",
        ),
        (
            "            if let Err(e) = r.page_stands() {\n",
            "            if let Err(e) = Ok(()) {\n",
            "Cursor::fill_page does not go to Reader::stands",
        ),
        (
            "                    return self.read_all_paged(key, f);\n",
            "                    self.begin_slow(false);\n",
            "Reader::read_all leaves its end to read_all_in, which no longer says `return self.read_all_paged(`",
        ),
        (
            "    fn read_sources<F: FnMut(&[u8]), const BELOW: bool>(",
            "    fn read_the_sources<F: FnMut(&[u8]), const BELOW: bool>(",
            "read_sources: 0 fns of this name",
        ),
    ];
    for (from, to, says) in swaps {
        assert_eq!(
            text.matches(from).count(),
            1,
            "the red input's anchor: {from}"
        );
        let e = read_ends_check(&text.replacen(from, to, 1)).expect_err(says);
        assert!(e.contains(says), "{says}: {e}");
    }
    let at = "    pub fn scan<F: FnMut(&[u8], &[u8])>(\n";
    assert_eq!(text.matches(at).count(), 1, "the red input's anchor");
    let new = "    pub fn read_first<F: FnMut(&[u8])>(&self, key: &[u8], mut f: F) -> Result<u64> {\n        \
               let _e = self.enter();\n        let st = self.state();\n        \
               self.read_sources(st, key, |v| f(v))\n    }\n\n";
    let e = read_ends_check(&text.replacen(at, &format!("{new}{at}"), 1))
        .expect_err("a read that ends nowhere");
    assert!(
        e.contains("Reader::read_first: line ") && e.contains("calls read_sources"),
        "{e}"
    );
    assert!(
        e.contains("Reader::read_first: a pub fn that hands records to a callback"),
        "{e}"
    );
    // One that walks the store itself, by none of the listed reads.
    let walks = "    pub fn read_newest<F: FnMut(&[u8])>(&self, key: &[u8], mut f: F) -> Result<u64> {\n        \
                 let _e = self.enter();\n        let _ = (key, &mut f);\n        Ok(0)\n    }\n\n";
    let e = read_ends_check(&text.replacen(at, &format!("{walks}{at}"), 1))
        .expect_err("a read by no listed function");
    assert!(
        e.contains("Reader::read_newest: a pub fn that hands records to a callback"),
        "{e}"
    );
}

/// The names `code` binds a caught error to: the argument of a closure
/// handed to `map_err`, `map`, `or_else`, `unwrap_or_else` or
/// `inspect_err`, an `Err(e)` pattern, and a binding typed an `Error`
/// (`e: std::io::Error`, `e: &Error`). `rewordings` adds the name whose
/// kind an `Error::new` takes (`e.kind()`), however it was bound.
fn error_bindings(code: &[char]) -> BTreeSet<String> {
    let word_at = |mut k: usize| {
        let from = k;
        while k < code.len() && is_word(code[k]) {
            k += 1;
        }
        (code[from..k].iter().collect::<String>(), k)
    };
    let mut out = BTreeSet::new();
    for i in 0..code.len() {
        let handed = |m: &str| {
            let end = back_ws(code, i);
            end >= m.len() && starts(code, end - m.len(), m)
        };
        if code[i] == '|'
            && [
                "map_err(",
                "map(",
                "or_else(",
                "unwrap_or_else(",
                "inspect_err(",
            ]
            .into_iter()
            .any(handed)
        {
            let mut k = skip_ws(code, i + 1);
            if starts(code, k, "mut ") {
                k = skip_ws(code, k + 4);
            }
            let (w, end) = word_at(k);
            let after = skip_ws(code, end);
            if !w.is_empty() && matches!(code.get(after), Some('|' | ':')) {
                out.insert(w);
            }
        } else if starts(code, i, "Err(") && boundary_before(code, i) {
            let mut k = skip_ws(code, i + 4);
            for lead in ["ref ", "mut "] {
                if starts(code, k, lead) {
                    k = skip_ws(code, k + lead.len());
                }
            }
            let (w, end) = word_at(k);
            if !w.is_empty() && code.get(skip_ws(code, end)) == Some(&')') {
                out.insert(w);
            }
        } else if code[i] == ':' && code.get(i + 1) != Some(&':') && i > 0 && code[i - 1] != ':' {
            // `name: Type`, the type a path that ends in `Error`.
            let end = back_ws(code, i);
            let mut from = end;
            while from > 0 && is_word(code[from - 1]) {
                from -= 1;
            }
            let mut k = skip_ws(code, i + 1);
            if code.get(k) == Some(&'&') {
                k = skip_ws(code, k + 1);
            }
            let ty_from = k;
            while k < code.len() && (is_word(code[k]) || code[k] == ':') {
                k += 1;
            }
            let ty: String = code[ty_from..k].iter().collect();
            if from < end && (ty == "Error" || ty.ends_with("::Error")) {
                out.insert(code[from..end].iter().collect());
            }
        }
    }
    out
}

/// The arguments of the call whose `(` is just before `open`, split at
/// its own commas, and the index past its `)`: brackets counted and
/// string literals passed over.
fn call_args(s: &[char], open: usize) -> (Vec<(usize, usize)>, usize) {
    let (mut depth, mut from, mut k) = (0usize, open, open);
    let mut args = Vec::new();
    while k < s.len() {
        match s[k] {
            '"' => {
                k += 1;
                while k < s.len() && s[k] != '"' {
                    k += usize::from(s[k] == '\\') + 1;
                }
            }
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' if depth == 0 => {
                if skip_ws(s, from) < k {
                    args.push((from, k));
                }
                return (args, k + 1);
            }
            ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                args.push((from, k));
                from = k + 1;
            }
            _ => {}
        }
        k += 1;
    }
    (args, k)
}

/// A site of the library that words a new `io::Error` from a caught one's
/// words, in code outside the tests, by (file, line, words, function): the
/// crate's `err`, `Error::other` or `Error::new`, whatever its kind
/// argument, whose message is a `format!` that shows a caught error --
/// inline (`{e}`, `{e:?}`) or as an argument (`{}` with `e`, or with
/// `e.to_string()`) -- or the caught error's `to_string()` itself, the
/// caught error under any name the function binds one to
/// (`error_bindings`). The words are the `format!`'s literal, or the
/// message as written. Such a site drops the mark a failed sync carries
/// (`vault::SyncFailed`), and with it the store's keeping of the failure:
/// every one goes through `vault::context`, `vault::damaged` or
/// `vault::reworded`, which keep the mark, the caught error's kind (but
/// for `damaged`'s) and the caught error as the source, or is named in
/// `REWORDED_EXEMPT` with its reason.
fn rewordings(src: &BTreeMap<String, String>) -> Vec<(String, usize, String, String)> {
    let mut out = Vec::new();
    for (file, text) in src.iter().filter(|(f, _)| f.ends_with(".rs")) {
        let lines = regions(text);
        let mut s: Vec<char> = Vec::new();
        let mut line_of: Vec<usize> = Vec::new();
        for (ln, l) in lines.iter().enumerate() {
            let code = if l.test { "" } else { l.code.as_str() };
            for c in code.chars().chain(std::iter::once('\n')) {
                s.push(c);
                line_of.push(ln);
            }
        }
        // The function a site is in, and what it binds a caught error to,
        // read from the function's start to the site.
        let mut fn_at = 0usize;
        let mut fn_name = String::new();
        for i in 0..s.len() {
            if starts(&s, i, "fn ") && boundary_before(&s, i) {
                let k = skip_ws(&s, i + 3);
                let mut end = k;
                while end < s.len() && is_word(s[end]) {
                    end += 1;
                }
                if end > k {
                    fn_at = i;
                    fn_name = s[k..end].iter().collect();
                }
                continue;
            }
            let ctor = ["Error::new(", "Error::other(", "err("]
                .into_iter()
                .find(|c| starts(&s, i, c));
            let Some(ctor) = ctor else { continue };
            if ctor == "err(" && i > 0 && (is_word(s[i - 1]) || s[i - 1] == '.') {
                continue;
            }
            let (args, _) = call_args(&s, i + ctor.len());
            if args.len() != if ctor == "Error::new(" { 2 } else { 1 } {
                continue;
            }
            let (mut from, to) = *args.last().expect("counted");
            from = skip_ws(&s, from);
            if s.get(from) == Some(&'&') {
                from = skip_ws(&s, from + 1);
            }
            let mut caught = error_bindings(&s[fn_at..i]);
            // An error of a caught one's kind, whatever its words: a new
            // error in the caught one's place, which leaves the caught one
            // and the payload it carried behind.
            let mut kinded = false;
            if ctor == "Error::new(" {
                let kind: String = s[args[0].0..args[0].1]
                    .iter()
                    .filter(|c| !c.is_whitespace())
                    .collect();
                if let Some(name) = kind.strip_suffix(".kind()") {
                    caught.insert(name.to_string());
                    kinded = true;
                }
            }
            let words_of = |from: usize, to: usize| {
                let mut words = Vec::new();
                let mut k = from;
                while k < to {
                    if is_word(s[k]) {
                        let w0 = k;
                        while k < to && is_word(s[k]) {
                            k += 1;
                        }
                        words.push(s[w0..k].iter().collect::<String>());
                    } else {
                        k += 1;
                    }
                }
                words
            };
            if starts(&s, from, "format!(") {
                let (fargs, _) = call_args(&s, from + "format!(".len());
                let Some(&(lit_from, lit_to)) = fargs.first() else {
                    continue;
                };
                let lit_from = skip_ws(&s, lit_from);
                if s.get(lit_from) != Some(&'"') {
                    continue;
                }
                let lit_to = back_ws(&s, lit_to);
                let literal: String = s[lit_from + 1..lit_to.saturating_sub(1)].iter().collect();
                // Shown inline: `{name}` or `{name:..}`.
                let lc: Vec<char> = literal.chars().collect();
                let mut shown: Vec<String> = Vec::new();
                for (k, _) in lc.iter().enumerate().filter(|(_, c)| **c == '{') {
                    let mut end = k + 1;
                    while end < lc.len() && is_word(lc[end]) {
                        end += 1;
                    }
                    if end > k + 1 && matches!(lc.get(end), Some('}' | ':')) {
                        shown.push(lc[k + 1..end].iter().collect());
                    }
                }
                // Or handed in: any argument that names it.
                for &(a, b) in &fargs[1..] {
                    shown.extend(words_of(a, b));
                }
                if kinded || shown.iter().any(|w| caught.contains(w)) {
                    out.push((file.clone(), line_of[i] + 1, literal, fn_name.clone()));
                }
            } else {
                let msg: String = s[from..back_ws(&s, to)].iter().collect();
                let named = msg
                    .strip_suffix(".to_string()")
                    .is_some_and(|name| caught.contains(name));
                if kinded || named {
                    out.push((file.clone(), line_of[i] + 1, msg, fn_name.clone()));
                }
            }
        }
    }
    out
}

/// The sites that word a new error from a caught one and are not to keep
/// its mark, by file, function and the start of the words, with how many
/// sites of the function carry those words and the reason. A site is
/// exempt by its name and its count: a second site under a name is red
/// until it is counted here with the first.
const REWORDED_EXEMPT: &[(&str, &str, &str, usize, &str)] = &[
    (
        "src/db/vault.rs",
        "master",
        "the caller's cipher could not be placed in memory kept out of a core file: {e}",
        1,
        "the placement of the caller's key in locked memory, kept as its words: no error to carry",
    ),
    (
        "src/error.rs",
        "marked",
        "Marked(kind, e)",
        1,
        "the library's mark of a kind, which carries the caught error whole",
    ),
    (
        "src/db.rs",
        "error",
        "UnreadInput(i, why)",
        1,
        "a merge's input by its place, around the damage a walk found in a record, which no sync answered; it carries the error whole, and `named` takes it out",
    ),
    (
        "src/error.rs",
        "of_file",
        "OfFile { words, cause }",
        1,
        "a file's name before the system's answer, which it carries whole; a failed sync's goes \
         through `vault::said`, which keeps the mark",
    ),
    (
        "src/db/vault.rs",
        "sync_failed",
        "SyncFailed(e)",
        1,
        "the mark itself, which carries the caught error whole",
    ),
    (
        "src/db/vault.rs",
        "copied",
        "e.to_string()",
        1,
        "`copied` itself, a copy of an error with no raw code under it: its kind and its words, the mark left to whoever rewords it",
    ),
    (
        "src/db/zfile.rs",
        "write_pages",
        "z build: a page fails the reader's checks: {e}",
        1,
        "a page's check: the caught error is a ZError, never a sync's",
    ),
    (
        "src/db/zfile.rs",
        "write_stride",
        "z build: the stride trailer: {e}",
        1,
        "the trailer's encoding: a ZError, never a sync's",
    ),
    (
        "src/db/zfile.rs",
        "sample_of",
        "z sample: a page fails its own parse: {e}",
        1,
        "a page's parse: a ZError, never a sync's",
    ),
    (
        "src/db/zfile.rs",
        "sample_of",
        "z sample: a page fails its own decode: {e}",
        1,
        "a group's decode: a ZError, never a sync's",
    ),
    (
        "src/db/zfile.rs",
        "sample_of",
        "z sample: a group fails its own walk: {e}",
        1,
        "a group's walk: a ZError, never a sync's",
    ),];

/// What is wrong with `hits` against `REWORDED_EXEMPT`: each site under no
/// exemption, and each exemption that does not name as many sites as it
/// says.
fn rewording_faults(hits: &[(String, usize, String, String)]) -> Vec<String> {
    let under = |f: &str, func: &str, lit: &str| {
        REWORDED_EXEMPT
            .iter()
            .position(|(ef, efn, el, _, _)| *ef == f && *efn == func && lit.starts_with(el))
    };
    let mut out: Vec<String> = hits
        .iter()
        .filter(|(f, _, lit, func)| under(f, func, lit).is_none())
        .map(|(f, ln, lit, func)| {
            format!("{f}:{ln}: {func}: \"{lit}\": outside vault's rewordings")
        })
        .collect();
    for (i, (ef, efn, el, n, why)) in REWORDED_EXEMPT.iter().enumerate() {
        let got = hits
            .iter()
            .filter(|(f, _, lit, func)| under(f, func, lit) == Some(i))
            .count();
        if got != *n {
            out.push(format!(
                "{ef}: {efn}: \"{el}\": the exemption counts {n} sites and names {got} ({why})"
            ));
        }
    }
    out
}

/// Every error the library words from a caught one keeps the mark a
/// failed sync carries: through `vault::context` or `vault::reworded`, or
/// named exempt with its count and its reason. A site written straight
/// with `err(&format!(".. {e}"))` would answer a failed sync once, as a
/// plain error, where the store keeps it.
#[test]
fn every_error_the_library_rewords_keeps_the_sync_mark() {
    let src = sources(&root());
    let faults = rewording_faults(&rewordings(&src));
    assert!(
        faults.is_empty(),
        "an error worded from a caught one, which drops a failed sync's mark:\n  {}",
        faults.join("\n  ")
    );
}

/// An exemption covers the sites it counts and no more: a second read in
/// an exempt function, worded as the first, is red, and so is a site in a
/// function no exemption names, a read's or not.
#[test]
fn a_site_planted_beside_an_exempt_one_is_red() {
    let src = sources(&root());
    let mut hits = rewordings(&src);
    assert!(
        rewording_faults(&hits).is_empty(),
        "premise: the tree is green"
    );
    hits.push((
        "src/db/zfile.rs".to_string(),
        1,
        "z build: the stride trailer: {e}".to_string(),
        "write_stride".to_string(),
    ));
    let faults = rewording_faults(&hits);
    assert!(
        faults.len() == 1 && faults[0].contains("write_stride") && faults[0].contains("names 2"),
        "a second site under an exempt name: {faults:?}"
    );
    hits.pop();
    hits.push((
        "src/db.rs".to_string(),
        1,
        "segment read: {e}".to_string(),
        "read_newest".to_string(),
    ));
    let faults = rewording_faults(&hits);
    assert!(
        faults.len() == 1 && faults[0].contains("read_newest: \"segment read: {e}\""),
        "a read's site in a function no exemption names: {faults:?}"
    );
}

/// The check finds a site planted in each of the shapes it reads, on one
/// line and across lines -- the caught error shown inline, under another
/// name, by position and through `to_string`, under a kind that is the
/// caught error's own, the caught error's words alone, and an error of its kind in words of its own -- and none in a
/// test module, through `context` or `reworded`, or that shows no error.
#[test]
fn a_planted_rewording_is_found() {
    let planted = r#"
fn a(e: std::io::Error) -> supdb::Error {
    err(&format!("segment read: {e}"))
}
fn b(r: supdb::Result<()>) -> supdb::Result<()> {
    r.map_err(|e| {
        std::io::Error::other(format!(
            "seal finish: {e:?}"
        ))
    })
}
fn c(e: std::io::Error) -> supdb::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, format!("x: {e}"))
}
fn d(e: std::io::Error) -> supdb::Error {
    vault::context(e, "segment read")
}
fn h(e: std::io::Error) -> supdb::Error {
    std::io::Error::new(e.kind(), format!("of its kind: {e}"))
}
fn i(r: supdb::Result<()>) -> supdb::Result<()> {
    r.map_err(|failed| err(&format!("another name: {failed}")))
}
fn j(e: std::io::Error) -> supdb::Error {
    std::io::Error::other(format!("by position: {}", e))
}
fn k(e: &std::io::Error) -> supdb::Error {
    err(&format!("its words: {}", e.to_string()))
}
fn l(held: &Option<std::io::Error>) -> supdb::Error {
    let kept = held.as_ref().expect("one");
    std::io::Error::new(kept.kind(), kept.to_string())
}
fn m(e: std::io::Error) -> supdb::Error {
    vault::reworded(&e, format!("of its kind: {e}"))
}
fn n(count: u64) -> supdb::Error {
    std::io::Error::new(std::io::ErrorKind::Other, format!("{} keys", count))
}
fn f(n: u64) -> supdb::Error {
    err(&format!("{n} keys: {e_count}"))
}
fn m(e: std::io::Error) -> supdb::Error {
    std::io::Error::new(e.kind(), "of its kind, in words of its own")
}
#[cfg(test)]
mod tests {
    fn g(e: std::io::Error) -> supdb::Error {
        err(&format!("in a test: {e}"))
    }
}
"#;
    let src: BTreeMap<String, String> =
        [("src/planted.rs".to_string(), planted.to_string())].into();
    let hits = rewordings(&src);
    let lits: Vec<&str> = hits.iter().map(|(_, _, l, _)| l.as_str()).collect();
    assert_eq!(
        lits,
        vec![
            "segment read: {e}",
            "seal finish: {e:?}",
            "x: {e}",
            "of its kind: {e}",
            "another name: {failed}",
            "by position: {}",
            "its words: {}",
            "kept.to_string()",
            "\"of its kind, in words of its own\""
        ],
        "{hits:?}"
    );
}

// ---- the hidden set ------------------------------------------------------
//
// What the library as it ships carries hidden from its docs, held by
// `tests/data/hidden.txt`: an item marked `#[doc(hidden)]` that no
// `cfg(feature = "testing")` takes out of a build without the tests' seams.
// Every such item is a row, and every row such an item; a row's class says
// why it stands, and an arm's row names the suite's arms that set it, each
// of which the suite defines and the field each sets. Across a change,
// `sh scripts/check.sh lists` holds the list to going down
// (scripts/ratchet.py): a new hidden item is growth, declared or refused.

/// The classes a row of `tests/data/hidden.txt` may give.
/// A new count the suite reads needs none: it is a field of `Stats` or
/// `ReaderStats`, documented, or a test's under the feature.
const HIDDEN_CLASSES: [&str; 3] = ["arm", "suite", "internal"];

/// The module path of a file under `src/` (`src/db/zfile.rs` is
/// `db::zfile`, `src/lib.rs` the crate's root, `crate`).
fn hidden_module(file: &str) -> String {
    let p = file.trim_start_matches("src/").trim_end_matches(".rs");
    match p {
        "lib" => "crate".to_string(),
        _ => p.replace('/', "::"),
    }
}

/// The type an `impl`'s header names as its self type (`Blob` of
/// `impl<B: Bytes> Blob<B> {`, `Db` of `impl Drop for Db {`).
fn impl_self(header: &str) -> String {
    let mut h = header
        .trim()
        .trim_start_matches("impl")
        .trim_end_matches('{');
    // The impl's own generics.
    if h.starts_with('<') {
        let mut depth = 0i32;
        for (i, c) in h.char_indices() {
            match c {
                '<' => depth += 1,
                '>' => {
                    depth -= 1;
                    if depth == 0 {
                        h = &h[i + 1..];
                        break;
                    }
                }
                _ => {}
            }
        }
    }
    let h = h.split(" for ").last().unwrap_or(h).trim();
    let name: String = h
        .split(|c: char| c == '<' || c.is_whitespace())
        .next()
        .unwrap_or("")
        .rsplit("::")
        .next()
        .unwrap_or("")
        .to_string();
    name
}

/// The hidden items of the library as it ships, by name (`Options::compact`,
/// `Db::crash`, `db::ZStride`), each with where it stands.
fn hidden_items(src: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (file, text) in src {
        if !file.ends_with(".rs") {
            continue;
        }
        let lines: Vec<&str> = text.lines().collect();
        for (i, l) in lines.iter().enumerate() {
            if l.trim() != "#[doc(hidden)]" {
                continue;
            }
            // The item's whole attribute block, above and below the mark.
            let mut top = i;
            while top > 0 {
                let t = lines[top - 1].trim();
                if t.starts_with("#[") || t.starts_with("///") {
                    top -= 1;
                } else {
                    break;
                }
            }
            let mut at = i + 1;
            while at < lines.len() {
                let t = lines[at].trim();
                if t.starts_with("#[") || t.starts_with("//") {
                    at += 1;
                } else {
                    break;
                }
            }
            if lines[top..at]
                .iter()
                .any(|a| a.trim() == "#[cfg(feature = \"testing\")]")
            {
                continue;
            }
            let item = lines[at].trim();
            let ind = lines[at].len() - lines[at].trim_start().len();
            let rest = item
                .trim_start_matches("pub(crate) ")
                .trim_start_matches("pub ")
                .trim_start_matches("unsafe ")
                .trim_start_matches("const fn ");
            let name = if let Some(r) = rest.strip_prefix("fn ") {
                r.split(['(', '<']).next().unwrap_or("").to_string()
            } else if let Some(r) = [
                "struct ", "enum ", "type ", "const ", "static ", "mod ", "trait ",
            ]
            .iter()
            .find_map(|k| rest.strip_prefix(k))
            {
                r.split(|c: char| !(c.is_alphanumeric() || c == '_'))
                    .next()
                    .unwrap_or("")
                    .to_string()
            } else if let Some(r) = rest.strip_prefix("use ") {
                r.trim_end_matches(';').to_string()
            } else {
                rest.split(':').next().unwrap_or("").to_string()
            };
            // What the item is a member of: the nearest line above it, less
            // indented, that opens an impl, a struct or an enum.
            let mut owner = hidden_module(file);
            if ind > 0 {
                for j in (0..i).rev() {
                    let t = lines[j];
                    let tind = t.len() - t.trim_start().len();
                    if t.trim().is_empty() || tind >= ind {
                        continue;
                    }
                    let tt = t.trim().trim_start_matches("pub ");
                    if tt.starts_with("impl") {
                        owner = impl_self(tt);
                    } else if let Some(r) = ["struct ", "enum ", "trait "]
                        .iter()
                        .find_map(|k| tt.strip_prefix(k))
                    {
                        owner = r
                            .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                            .next()
                            .unwrap_or("")
                            .to_string();
                    } else {
                        continue;
                    }
                    break;
                }
            }
            out.insert(format!("{owner}::{name}"), format!("{file}:{}", at + 1));
        }
    }
    out
}

/// `tests/data/hidden.txt`'s rows: item, class, note.
fn hidden_rows(listed: &str) -> Result<BTreeMap<String, (String, String)>, String> {
    let mut out = BTreeMap::new();
    for (n, l) in listed.lines().enumerate() {
        if l.trim().is_empty() || l.starts_with('#') {
            continue;
        }
        let c: Vec<&str> = l.split('\t').collect();
        let bad = |why: &str| format!("tests/data/hidden.txt line {}: {why}: {l}", n + 1);
        if c.len() != 3 || c[2].trim().is_empty() {
            return Err(bad("not three columns, the third a note"));
        }
        if !HIDDEN_CLASSES.contains(&c[1]) {
            return Err(bad("a class the list does not have"));
        }
        if out
            .insert(c[0].to_string(), (c[1].to_string(), c[2].to_string()))
            .is_some()
        {
            return Err(bad("an item listed twice"));
        }
    }
    Ok(out)
}

/// The hidden set against the list, both ways, and every arm's row against
/// the suite (`engines`, the text of `bench/src/engines.rs`): each arm it
/// names defined there by its name, and the field set there.
fn check_hidden(src: &BTreeMap<String, String>, listed: &str, engines: &str) -> Result<(), String> {
    let rows = hidden_rows(listed)?;
    let have = hidden_items(src);
    let mut bad = Vec::new();
    for (item, at) in &have {
        if !rows.contains_key(item) {
            bad.push(format!(
                "{at}: {item} is hidden in the library as it ships and is on no row of \
                 tests/data/hidden.txt: put it under `cfg(feature = \"testing\")`, or list it \
                 with its class"
            ));
        }
    }
    for (item, (class, note)) in &rows {
        if !have.contains_key(item) {
            bad.push(format!(
                "tests/data/hidden.txt: {item} is listed and no hidden item of the library as \
                 it ships: take its row out"
            ));
            continue;
        }
        if class == "arm" {
            let field = item.rsplit("::").next().unwrap_or("");
            // A field set in a literal or by assignment, or a builder's
            // method called with the arm's value.
            let set = [
                format!("{field}:"),
                format!(".{field} ="),
                format!(".{field}("),
            ];
            if !set.iter().any(|s| engines.contains(s.as_str())) {
                bad.push(format!(
                    "tests/data/hidden.txt: {item} is an arm's and the suite sets no `{field}`"
                ));
            }
            for arm in note.split(',').map(str::trim) {
                if !engines.contains(&format!("\"{arm}\"")) {
                    bad.push(format!(
                        "tests/data/hidden.txt: {item} names the arm `{arm}`, which the suite \
                         does not define"
                    ));
                }
            }
        }
    }
    if bad.is_empty() {
        Ok(())
    } else {
        Err(bad.join("\n"))
    }
}

fn hidden_listed(root: &Path) -> String {
    std::fs::read_to_string(root.join("tests/data/hidden.txt"))
        .expect("tests/data/hidden.txt reads")
}

fn engines_text(root: &Path) -> String {
    std::fs::read_to_string(root.join("bench/src/engines.rs")).expect("bench/src/engines.rs reads")
}

#[test]
fn the_hidden_set_is_the_list() {
    let root = root();
    if std::env::var_os("SUPDB_HIDDEN_PRINT").is_some() {
        for (item, at) in hidden_items(&sources(&root)) {
            println!("{item}\t{at}");
        }
    }
    if let Err(e) = check_hidden(&sources(&root), &hidden_listed(&root), &engines_text(&root)) {
        panic!("the hidden set of the library as it ships:\n{e}");
    }
}

#[test]
fn a_hidden_item_the_list_does_not_name_fails_and_one_under_the_feature_does_not() {
    let root = root();
    let (listed, engines) = (hidden_listed(&root), engines_text(&root));
    let planted = |cfg: &str| {
        edited("src/db.rs", |t| {
            t.replacen(
                "impl Default for Options {",
                &format!(
                    "impl Options {{\n    {cfg}#[doc(hidden)]\n    pub fn planted_seam(&self) {{}}\n}}\n\nimpl Default for Options {{"
                ),
                1,
            )
        })
    };
    let e = check_hidden(&planted(""), &listed, &engines).expect_err("a new hidden item");
    assert!(e.contains("Options::planted_seam is hidden"), "{e}");
    check_hidden(
        &planted("#[cfg(feature = \"testing\")]\n    "),
        &listed,
        &engines,
    )
    .expect("an item under the feature is not in the library as it ships");
}

#[test]
fn a_row_with_no_item_fails_and_so_does_an_arm_the_suite_does_not_have() {
    let root = root();
    let (listed, engines) = (hidden_listed(&root), engines_text(&root));
    let src = sources(&root);
    let gone = format!("{listed}Options::planted_gone\tinternal\ta row of nothing\n");
    let e = check_hidden(&src, &gone, &engines).expect_err("a row of nothing");
    assert!(
        e.contains("Options::planted_gone is listed and no hidden item"),
        "{e}"
    );
    // An arm's row whose arm the suite does not define, and one whose field
    // the suite does not set.
    let (item, arms) = hidden_rows(&listed)
        .unwrap()
        .into_iter()
        .find(|(_, (c, _))| c == "arm")
        .map(|(i, (_, n))| (i, n))
        .expect("the list has an arm's row");
    let renamed = listed.replace(
        &format!("{item}\tarm\t{arms}"),
        &format!("{item}\tarm\tsupdb-planted"),
    );
    let e = check_hidden(&src, &renamed, &engines).expect_err("an arm the suite lacks");
    assert!(e.contains("names the arm `supdb-planted`"), "{e}");
    let field = item.rsplit("::").next().unwrap();
    let unset = engines
        .replace(&format!("{field}:"), "planted_field:")
        .replace(&format!(".{field} ="), ".planted_field =");
    let e = check_hidden(&src, &listed, &unset).expect_err("a field the suite never sets");
    assert!(e.contains(&format!("the suite sets no `{field}`")), "{e}");
    // An arm's builder method, set by its call: held while the suite calls
    // it and refused where it does not.
    let method = "StoreCipher::merges_beside_cache";
    assert_eq!(
        hidden_rows(&listed)
            .unwrap()
            .get(method)
            .map(|(c, _)| c.as_str()),
        Some("arm"),
        "premise: the list has a builder method's arm row"
    );
    let uncalled = engines.replace(".merges_beside_cache(", ".planted_method(");
    let e = check_hidden(&src, &listed, &uncalled).expect_err("a method the suite never calls");
    assert!(e.contains("the suite sets no `merges_beside_cache`"), "{e}");
    // And a row of a class the list does not have, a statistic's among
    // them -- a count the suite reads is a field of the stats -- and an
    // experiment's, every one of which is gone or an arm.
    for class in ["seam", "statistic", "experiment"] {
        let classed = listed.replacen("\tinternal\t", &format!("\t{class}\t"), 1);
        let e = check_hidden(&src, &classed, &engines).expect_err("a class the list lacks");
        assert!(e.contains("a class the list does not have"), "{e}");
    }
}

/// The `io::ErrorKind`s the library names outside its tests, each with the
/// line it is named on, and the kinds `error.rs`'s map (`kind_of`) gives an
/// arm of their own.
fn io_kinds_named(
    src: &BTreeMap<String, String>,
) -> (Vec<(String, usize, String)>, BTreeSet<String>) {
    const OURS: &[&str] = &[
        "Io", "Damaged", "Exists", "NoStore", "Locked", "Refused", "WrongKey", "Kept", "Internal",
    ];
    let mut named = Vec::new();
    for (file, text) in src
        .iter()
        .filter(|(f, _)| f.ends_with(".rs") && *f != "src/error.rs")
    {
        for (ln, l) in regions(text).iter().enumerate() {
            if l.test {
                continue;
            }
            let code = l.code.as_str();
            let mut at = 0;
            while let Some(i) = code[at..].find("ErrorKind::") {
                let start = at + i;
                let name: String = code[start + "ErrorKind::".len()..]
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                // The library's own kind, named as `crate::ErrorKind` or
                // `supdb::ErrorKind`, is not one of the system's.
                let ours = code[..start].ends_with("crate::") || code[..start].ends_with("supdb::");
                if !(ours || name.is_empty() || OURS.contains(&name.as_str())) {
                    named.push((file.clone(), ln + 1, name));
                }
                at = start + "ErrorKind::".len();
            }
        }
    }
    let map = &src["src/error.rs"];
    let body = &map[map.find("fn kind_of").expect("the map")..];
    let body = &body[..body.find("\n}\n").expect("the map's end")];
    let mut arms = BTreeSet::new();
    let mut at = 0;
    while let Some(i) = body[at..].find("K::") {
        let s = at + i + 3;
        let name: String = body[s..]
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        arms.insert(name);
        at = s;
    }
    (named, arms)
}

/// No error becomes the system's (`ErrorKind::Io`) by falling through the
/// map: every `io::ErrorKind` the library makes an error of, or matches
/// one by, has an arm of its own in `kind_of`, which reads the library's
/// kind from it.
#[test]
fn every_io_kind_the_library_names_has_its_arm_in_the_map() {
    let (named, arms) = io_kinds_named(&sources(&root()));
    assert!(
        named.len() > 50,
        "premise: the library's kinds found: {}",
        named.len()
    );
    let missing: Vec<String> = named
        .iter()
        .filter(|(_, _, k)| !arms.contains(k))
        .map(|(f, ln, k)| format!("{f}:{ln}: ErrorKind::{k}"))
        .collect();
    assert!(
        missing.is_empty(),
        "kinds the library names with no arm of their own in error.rs's map:\n  {}",
        missing.join("\n  ")
    );
}

/// A kind named in the library and taken out of the map is found.
#[test]
fn a_kind_the_map_has_no_arm_for_is_found() {
    let mut src = sources(&root());
    let map = src["src/error.rs"].replace("K::InvalidInput", "K::Other");
    src.insert("src/error.rs".to_string(), map);
    let (named, arms) = io_kinds_named(&src);
    assert!(
        named.iter().any(|(_, _, k)| k == "InvalidInput") && !arms.contains("InvalidInput"),
        "the planted gap is found"
    );
}

/// A file on neither side names nothing of either: a path to the cipher's
/// module planted in one is refused.
#[test]
fn a_file_on_neither_side_naming_a_side_fails() {
    let listed = couplings(&root());
    for f in NEUTRAL_FILES {
        let src = edited(f, |t| {
            format!("{t}\npub(crate) fn probe() -> usize {{ crate::crypt::NONCE }}\n")
        });
        let e = check(&src, &listed).expect_err("a path to the cipher from a file on no side");
        assert!(
            e.contains(&format!("{f}:")) && e.contains("names an item of the crate's outside it"),
            "{e}"
        );
    }
}

/// The error vocabulary is named by the encryption side as std's is, and
/// nothing else of the crate is: a path from the cipher's module to the
/// segment reader stays a path out, beside every `crate::Result` there.
#[test]
fn the_encryption_side_naming_the_crate_beyond_its_error_fails() {
    let listed = couplings(&root());
    let src = edited("src/crypt.rs", |t| {
        format!("{t}\npub fn probe() -> crate::Result<usize> {{ Ok(crate::blob::Blob::<crate::bytes::VecBytes>::probe_len()) }}\n")
    });
    let e = check(&src, &listed).expect_err("a path to the reader from the cipher");
    assert!(
        e.contains("src/crypt.rs path out of the encryption modules code: 1 > 0"),
        "{e}"
    );
}

/// A form's method given to the crate's `Error`, named bare, is counted
/// as a method of a type both sides name; one given to std's `io::Error`,
/// written from `std`, is std's and not counted, though its last word is
/// the same.
#[test]
fn a_forms_impl_of_the_crates_error_is_counted_and_of_stds_is_not() {
    let listed = couplings(&root());
    let src = edited("src/db/zpages.rs", |t| {
        format!("{t}\nuse crate::Error;\ntrait WallProbe {{}}\nimpl WallProbe for Error {{}}\n")
    });
    let e = check(&src, &listed).expect_err("a form's impl of the crate's error");
    assert!(
        e.contains("src/db/zpages.rs impl of a seam or encryption type code: 1 > 0"),
        "{e}"
    );
    let src = edited("src/db/zpages.rs", |t| {
        format!("{t}\ntrait WallProbe {{}}\nimpl WallProbe for std::io::Error {{}}\n")
    });
    check(&src, &listed).expect("an impl of std's io::Error is std's");
}

// ---------------------------------------------------------------------------
// The sleeps: a sleep in a test is an item with its reason.
//
// Every `sleep` in `tests/` and in the library's test code (`cfg(test)`)
// is counted by (file, scope) and held exactly to `tests/data/sleeps.txt`,
// where each kept one says why no count can stand in for it; across a
// change, `sh scripts/check.sh lists` holds the file to going down
// (scripts/ratchet.py). A test waits for the count an event leaves
// (`tests/common`'s `wait_for`), never for time to pass. The count reads
// the code: a call (`thread::sleep(..)`, `sleep(..)`), and the function
// handed over as a value (`.unlent(thread::sleep)`), but not a method of
// that name (`.sleep()`) or its definition (`fn sleep`). A `use` that
// brings a sleep in is refused, since a call through a rename holds no
// `sleep` the count sees. `SUPDB_SLEEPS_PRINT=1` prints the measured table
// in the file's format.
// ---------------------------------------------------------------------------

type SleepKey = (String, String);

/// Every `.rs` file under `tests/`, by path from the root.
fn test_sources(root: &Path) -> BTreeMap<String, String> {
    fn walk(dir: &Path, root: &Path, out: &mut BTreeMap<String, String>) {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
            .expect("tests/ lists")
            .map(|e| e.expect("an entry").path())
            .collect();
        entries.sort();
        for p in entries {
            if p.is_dir() {
                walk(&p, root, out);
            } else if p.extension().is_some_and(|e| e == "rs") {
                let rel = p
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                let bytes = std::fs::read(&p).expect("a file under tests/ reads");
                out.insert(rel, String::from_utf8_lossy(&bytes).into_owned());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(&root.join("tests"), root, &mut out);
    out
}

/// The library's sources and the tests', together.
fn all_sources(root: &Path) -> BTreeMap<String, String> {
    let mut out = sources(root);
    out.extend(test_sources(root));
    out
}

/// The sleeps of `src`, by (file, scope), with the lines of each; or the
/// lines that bring a sleep in by a `use`.
#[allow(clippy::type_complexity)]
fn sleeps_measure(
    src: &BTreeMap<String, String>,
) -> Result<(BTreeMap<SleepKey, usize>, BTreeMap<SleepKey, Vec<usize>>), String> {
    let mut counts: BTreeMap<SleepKey, usize> = BTreeMap::new();
    let mut at: BTreeMap<SleepKey, Vec<usize>> = BTreeMap::new();
    let mut errs = Vec::new();
    for (f, text) in src.iter().filter(|(f, _)| f.ends_with(".rs")) {
        let all = f.starts_with("tests/");
        let lines = regions(text);
        let (s, line_of) = joined(&lines, true);
        let ws = words(&s);
        for (k, (i, w)) in ws.iter().enumerate() {
            if w != "sleep" {
                continue;
            }
            let l = &lines[line_of[*i]];
            if !all && !l.test {
                continue;
            }
            if k > 0 && ws[k - 1].1 == "fn" {
                continue;
            }
            let before = back_ws(&s, *i);
            if before > 0 && s[before - 1] == '.' {
                continue;
            }
            // Inside a `use`: the last `use` before it with no `;` between.
            let in_use = ws[..k]
                .iter()
                .rev()
                .find(|(_, w)| w == "use")
                .is_some_and(|(u, _)| !s[*u..*i].contains(&';'));
            let ln = line_of[*i] + 1;
            if in_use {
                errs.push(format!(
                    "{f}:{ln}: a use that brings a sleep in, which the sleep count cannot follow through a rename: call it as thread::sleep"
                ));
                continue;
            }
            let key = (f.clone(), l.scope.clone());
            *counts.entry(key.clone()).or_insert(0) += 1;
            at.entry(key).or_default().push(ln);
        }
    }
    if errs.is_empty() {
        Ok((counts, at))
    } else {
        Err(errs.join("\n"))
    }
}

/// `tests/data/sleeps.txt`: file, scope, count, reason.
fn sleeps_parse(text: &str) -> Result<BTreeMap<SleepKey, usize>, String> {
    let mut out = BTreeMap::new();
    for (i, l) in text.lines().enumerate() {
        if l.starts_with('#') || l.trim().is_empty() {
            continue;
        }
        let c: Vec<&str> = l.split('\t').collect();
        let bad = |why: &str| format!("tests/data/sleeps.txt line {}: {why}: {l}", i + 1);
        if c.len() < 4 || c[3].trim().is_empty() {
            return Err(bad("four columns, the last a reason"));
        }
        let n: usize = c[2]
            .parse()
            .map_err(|_| bad("a count that is not a number"))?;
        if n == 0 {
            return Err(bad("a count of zero"));
        }
        if out.insert((c[0].into(), c[1].into()), n).is_some() {
            return Err(bad("a key listed twice"));
        }
    }
    Ok(out)
}

/// The sleeps' verdict over `src` against the listed table.
fn sleeps_check(src: &BTreeMap<String, String>, listed: &str) -> Result<(), String> {
    let want = sleeps_parse(listed)?;
    let (have, at) = sleeps_measure(src)?;
    if std::env::var_os("SUPDB_SLEEPS_PRINT").is_some() {
        for ((file, scope), n) in &have {
            let lines: Vec<String> = at[&(file.clone(), scope.clone())]
                .iter()
                .map(|l| l.to_string())
                .collect();
            println!("{file}\t{scope}\t{n}\t? {}", lines.join(","));
        }
    }
    let keys: BTreeSet<&SleepKey> = have.keys().chain(want.keys()).collect();
    let mut errs = Vec::new();
    for k in keys {
        let (h, w) = (
            have.get(k).copied().unwrap_or(0),
            want.get(k).copied().unwrap_or(0),
        );
        if h == w {
            continue;
        }
        let (file, scope) = k;
        let lines = at
            .get(k)
            .map(|v| {
                v.iter()
                    .map(|l| l.to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        errs.push(if h > w {
            format!("{file} {scope}: {h} > {w} listed: a sleep with no reason (lines {lines}); wait for the count the event leaves, or list it with why none can")
        } else {
            format!("{file} {scope}: {h} < {w} listed: lower tests/data/sleeps.txt")
        });
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(errs.join("\n"))
    }
}

fn sleeps_listed(root: &Path) -> String {
    std::fs::read_to_string(root.join("tests/data/sleeps.txt"))
        .expect("tests/data/sleeps.txt reads")
}

#[test]
fn every_sleep_in_a_test_is_listed_with_its_reason() {
    let root = root();
    if let Err(e) = sleeps_check(&all_sources(&root), &sleeps_listed(&root)) {
        panic!("the sleeps:\n{e}");
    }
}

/// The syncs of a directory that leave no `dir-lost` where they fail, by file
/// and scope, how many there are, and why none is owed. Every other is
/// `vault::sync_dir` or `vault::HeldDir::sync`, which leave it.
const UNMARKED_DIR_SYNCS: &[(&str, &str, usize, &str)] = &[
    (
        "src/db.rs",
        "Db::create_in",
        4,
        "a creation whose sync fails is put back and is no store",
    ),
    (
        "src/db.rs",
        "sync_name",
        2,
        "a creation's directory, and those above it, before the store has a slot",
    ),
    (
        "src/db.rs",
        "put_back",
        1,
        "that creation's, which marks the directory itself where a store may stand after all",
    ),
    (
        "src/db.rs",
        "manifest_make_slots",
        1,
        "a creation's slots; an open's call marks",
    ),
    (
        "src/db.rs",
        "Db::dir_barrier",
        1,
        "each name the barrier was for gets a guard, and the guards' own sync marks",
    ),
    (
        "src/db.rs",
        "Maint::checkpoint_fill",
        1,
        "a checkpoint not yet under its name, removed where this fails",
    ),
    (
        "src/db.rs",
        "Maint::checkpoint_into",
        2,
        "the directory a checkpoint is in, which is the caller's and no store's",
    ),
    ("src/db/vault.rs", "HeldDir::sync", 1, "the call that marks"),
    (
        "src/db/vault.rs",
        "HeldDir::sync_unmarked",
        1,
        "the words of the failure",
    ),
    (
        "src/db/vault.rs",
        "dir_sync_failed",
        1,
        "the words of the failure",
    ),
    ("src/db/vault.rs", "sync_dir", 1, "the call that marks"),
    (
        "src/db/vault.rs",
        "sync_dir_alone",
        1,
        "the words of the failure",
    ),
    (
        "src/db/vault.rs",
        "write_marker",
        1,
        "a creation's; one over a marker that stands marks (`replace_marker`)",
    ),
];

/// The words that say a directory is synced with no mark for a failure: the
/// door's two functions, its sync of a filesystem for a directory's name, and
/// the wording of a directory's failed fsync, which each call of the system's
/// own is given.
const UNMARKED: [&str; 5] = [
    "sync_dir_alone",
    "sync_unmarked",
    "sync_made",
    "dir_sync_failed",
    "DIR_SYNCS",
];

/// The syncs of a directory in `src` with no mark for a failure
/// (`UNMARKED`), by file and scope, outside the tests.
fn unmarked_dir_syncs(src: &BTreeMap<String, String>) -> BTreeMap<(String, String), usize> {
    let mut out = BTreeMap::new();
    for (f, text) in src.iter().filter(|(f, _)| f.ends_with(".rs")) {
        let lines = regions(text);
        let (s, line_of) = joined(&lines, true);
        let ws = words(&s);
        for (k, (i, w)) in ws.iter().enumerate() {
            let l = &lines[line_of[*i]];
            let defined = k > 0 && ["fn", "const"].contains(&ws[k - 1].1.as_str());
            if UNMARKED.contains(&w.as_str()) && !l.test && !defined {
                *out.entry((f.clone(), l.scope.clone())).or_insert(0) += 1;
            }
        }
    }
    out
}

/// A sync of a store's directory that fails leaves `dir-lost`, whoever asks
/// for it, or is listed with why it leaves none: without it the next open
/// takes the names the failure was for as made, and acknowledges commits a
/// power cut takes with them.
#[test]
fn every_sync_of_a_directory_that_leaves_no_mark_is_listed_with_its_reason() {
    let src = sources(&root());
    let have = unmarked_dir_syncs(&src);
    let listed: BTreeMap<_, _> = UNMARKED_DIR_SYNCS
        .iter()
        .map(|(f, s, n, _)| ((f.to_string(), s.to_string()), *n))
        .collect();
    assert_eq!(have, listed, "left what the source has, right the list");
    assert!(UNMARKED_DIR_SYNCS.iter().all(|l| !l.3.is_empty()));
    // The count sees one made anywhere, by either name.
    for call in [
        "vault::sync_dir_alone(dir)",
        "self.dir_held.sync_unmarked()",
    ] {
        let mut src = src.clone();
        let text = src.get_mut("src/db.rs").unwrap();
        text.push_str(&format!("\nfn another() {{ let _ = {call}; }}\n"));
        assert_ne!(unmarked_dir_syncs(&src), listed, "{call}");
    }
}

// ---------------------------------------------------------------------------
// The scratch directory: one helper (`tests/common`'s `scratch`), unique by
// construction. No other file under `tests/` names the temp directory or
// spells a store's scratch name by hand, so no file keeps a copy of its own.
// ---------------------------------------------------------------------------

/// The lines of `src` (the tests' files) that make a scratch place by hand.
fn scratch_copies(src: &BTreeMap<String, String>) -> Vec<String> {
    let home = "tests/common/mod.rs";
    // Spelled in two pieces, so this file's own text is not a hit.
    let prefix = ["supdb", "next-"].join("-");
    let mut out = Vec::new();
    for (f, text) in src.iter().filter(|(f, _)| f.ends_with(".rs") && *f != home) {
        for (i, l) in regions(text).iter().enumerate() {
            let c: Vec<char> = l.flat.chars().collect();
            if words(&c).iter().any(|(_, w)| w == "temp_dir") {
                out.push(format!(
                    "{f}:{}: the temp directory named outside tests/common: make a scratch place with common::scratch",
                    i + 1
                ));
            } else if l.code.contains(&prefix) {
                out.push(format!(
                    "{f}:{}: a scratch name spelled by hand: make it with common::scratch",
                    i + 1
                ));
            }
        }
    }
    out
}

#[test]
fn the_tests_make_scratch_places_through_the_one_helper() {
    let copies = scratch_copies(&test_sources(&root()));
    assert!(copies.is_empty(), "{}", copies.join("\n"));
}

/// The lines of `src` that spell a store's scratch name outside the unit
/// tests' one helper.
fn unit_scratch_copies(src: &BTreeMap<String, String>) -> Vec<String> {
    let home = "src/scratch.rs";
    let prefix = ["supdb", "next-"].join("-");
    let mut out = Vec::new();
    for (f, text) in src.iter().filter(|(f, _)| *f != home) {
        for (i, _) in text.lines().enumerate().filter(|l| l.1.contains(&prefix)) {
            out.push(format!(
                "{f}:{}: a scratch name spelled by hand: make it with crate::scratch::path",
                i + 1
            ));
        }
    }
    out
}

#[test]
fn the_unit_tests_make_scratch_places_through_the_one_helper() {
    let mut src = sources(&root());
    let copies = unit_scratch_copies(&src);
    assert!(copies.is_empty(), "{}", copies.join("\n"));
    let prefix = ["supdb", "next-"].join("-");
    let home = &src["src/scratch.rs"];
    assert!(home.contains(&prefix), "premise: the helper is read");
    let text = src.get_mut("src/blob.rs").expect("a source file");
    text.push_str(&format!("\nfn d() -> &'static str {{ \"{prefix}x\" }}\n"));
    assert_eq!(unit_scratch_copies(&src).len(), 1);
}

#[test]
fn a_helper_of_a_files_own_fails_the_scratch_check() {
    let helper = "fn dir(name: &str) -> PathBuf {\n    let d = std::env::temp_dir().join(name);\n    let _ = std::fs::remove_dir_all(&d);\n    d\n}\n";
    for (f, planted) in [
        ("tests/planted.rs", helper.to_string()),
        (
            "tests/planted.rs",
            format!(
                "fn d() -> String {{ format!(\"{}x-{{}}\", std::process::id()) }}\n",
                ["supdb", "next-"].join("-")
            ),
        ),
        (
            "tests/common/other.rs",
            "use std::env::temp_dir;\nfn d() { let _ = temp_dir(); }\n".to_string(),
        ),
    ] {
        let mut src = test_sources(&root());
        src.insert(f.to_string(), planted.clone());
        let e = scratch_copies(&src);
        assert!(
            e.iter().any(|l| l.starts_with(&format!("{f}:"))),
            "{planted}: {e:?}"
        );
    }
    // The helper's own file is the one place the temp directory is named.
    assert!(test_sources(&root())["tests/common/mod.rs"].contains("temp_dir"));
}

#[test]
fn an_unlisted_sleep_fails_and_a_listed_one_passes() {
    let root = root();
    let listed = sleeps_listed(&root);
    // A sleep put first in a test of tests/db.rs, which lists none for it.
    let probe = "a_sleep_planted_for_the_check";
    let planted = |body: &str| {
        let mut src = all_sources(&root);
        let t = src["tests/db.rs"].clone();
        src.insert(
            "tests/db.rs".into(),
            format!("{t}\n#[test]\nfn {probe}() {{\n{body}\n}}\n"),
        );
        src
    };
    for body in [
        "    std::thread::sleep(std::time::Duration::from_millis(1));",
        "    thread::sleep(D);",
        "    let f = std::thread::sleep;\n    f(D);",
        "    [D].into_iter().for_each(std::thread::sleep);",
    ] {
        let e = sleeps_check(&planted(body), &listed).expect_err(body);
        assert!(
            e.contains(&format!("tests/db.rs {probe}: 1 > 0 listed")),
            "{body}: {e}"
        );
    }
    // Brought in by a use: refused, whatever it is called by.
    for body in [
        "    use std::thread::sleep;\n    sleep(D);",
        "    use std::thread::{sleep as nap};\n    nap(D);",
        "    use std::thread::{\n        self,\n        sleep,\n    };\n    sleep(D);",
    ] {
        let e = sleeps_check(&planted(body), &listed).expect_err(body);
        assert!(e.contains("a use that brings a sleep in"), "{body}: {e}");
    }
    // Listed, it passes; a method or a definition of the name is no sleep.
    let src = planted("    std::thread::sleep(D);");
    let more = format!("{listed}tests/db.rs\t{probe}\t1\ta reason\n");
    sleeps_check(&src, &more).expect("listed");
    let src = planted("    gate.sleep();\n    fn sleep() {}");
    sleeps_check(&src, &listed).expect("a method and a definition");
    // In the library, test code counts and the engine's does not.
    let mut src = all_sources(&root);
    let t = src["src/db/zselect.rs"].clone();
    src.insert(
        "src/db/zselect.rs".into(),
        format!("{t}\nfn engine_pause() {{ std::thread::sleep(D); }}\n#[cfg(test)]\nmod planted_sleeps {{\n    fn {probe}() {{\n        std::thread::sleep(D);\n    }}\n}}\n"),
    );
    let e = sleeps_check(&src, &listed).expect_err("a unit test's sleep");
    assert!(
        e.contains(&format!("src/db/zselect.rs {probe}: 1 > 0 listed"))
            && !e.contains("engine_pause"),
        "{e}"
    );
    // A listed one gone: the file is lowered.
    let more = format!("{listed}tests/db.rs\t{probe}\t1\ta reason\n");
    let e = sleeps_check(&all_sources(&root), &more).expect_err("lowered");
    assert!(e.contains("lower tests/data/sleeps.txt"), "{e}");
}

// ---------------------------------------------------------------------------
// The store's threads: each made where its count is kept past what it holds.
// ---------------------------------------------------------------------------

/// Where the library makes a thread, by (file, scope): `Life::thread`, which
/// runs a thread's whole body under the count a crash and a close wait for,
/// and those that hold none of the store's shared state, each with what
/// waits for it instead.
const THREADS: &[(&str, &str)] = &[
    ("src/db.rs", "Life::thread"),
    // What makes the named threads of the scopes here.
    ("src/db.rs", "StoreThread::spawn"),
    ("src/db.rs", "StoreThread::spawn_scoped"),
    // Joined by its writer's finish, on a counted thread.
    ("src/db.rs", "WriterHelper::spawn"),
    // Joined before the call that makes them returns.
    ("src/db.rs", "in_order"),
    // Joined by the open it is of, whichever way that ends.
    ("src/db.rs", "LogSyncs::begin"),
    ("src/flatindex.rs", "on_threads"),
    // Holds the cache weakly, and joined where the cache is dropped.
    ("src/db/pager.rs", "Pager::make"),
    // The tests' seams, each joined by the test that asks for it.
    ("src/db.rs", "Db::release_seal_landing_once_taken"),
    ("src/db.rs", "Db::release_seal_after"),
    ("src/db.rs", "Db::look_after_a_landing"),
    ("src/db.rs", "Db::release_trim_after"),
];

/// The spawns of the library's own code, by (file, scope, line).
fn threads_made(src: &BTreeMap<String, String>) -> Vec<(String, String, usize)> {
    let mut out = Vec::new();
    // The models' threads are the model checker's.
    let lib = |f: &str| f.ends_with(".rs") && f != "src/db/loom_models.rs";
    for (f, text) in src.iter().filter(|(f, _)| lib(f)) {
        let lines = regions(text);
        let (s, line_of) = joined(&lines, true);
        let ws = words(&s);
        for (k, (i, w)) in ws.iter().enumerate() {
            let l = &lines[line_of[*i]];
            let makes = ["spawn", "spawn_scoped", "start_thread"].contains(&&**w);
            let made = makes && (k == 0 || ws[k - 1].1 != "fn");
            // `WriterHelper::spawn(..)` and its like are calls of the scopes
            // the list names.
            let called = k > 0 && ws[k - 1].1.ends_with("Helper");
            if made && !called && !l.test {
                out.push((f.clone(), l.scope.clone(), line_of[*i] + 1));
            }
        }
    }
    out
}

/// The spawns no entry of `THREADS` names, and the entries that name none.
fn threads_check(src: &BTreeMap<String, String>) -> Result<(), String> {
    let made = threads_made(src);
    let listed = |f: &str, s: &str| THREADS.contains(&(f, s));
    let mut errs: Vec<String> = made
        .iter()
        .filter(|(f, s, _)| !listed(f, s))
        .map(|(f, s, ln)| format!("{f}:{ln}: {s} makes a thread that is not Life::thread's"))
        .collect();
    for (f, s) in THREADS {
        if !made.iter().any(|(mf, ms, _)| mf == f && ms == s) {
            errs.push(format!("{f} {s} makes no thread: take it off THREADS"));
        }
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(errs.join("\n"))
    }
}

/// Every thread that holds the store's shared state is made by
/// `Life::thread`, whose count outlives what the thread holds: a thread made
/// apart from it, with a count kept as a local of its closure, gives the
/// count up before the state its closure captured.
#[test]
fn every_thread_of_the_stores_is_made_under_its_count() {
    threads_check(&sources(&root())).unwrap_or_else(|e| panic!("{e}"));
}

/// A thread made anywhere else is found, however it is made.
#[test]
fn a_thread_made_past_its_count_is_found() {
    for line in [
        "std::thread::spawn(|| {});",
        "let _ = std::thread::Builder::new().spawn(|| {});",
        "let _ = b\n        .spawn(|| {});",
        "std::thread::scope(|s| { s.spawn(|| {}); });",
        "let _ = crate::bytes::start_thread(\"supdb-x\", 1, || {});",
        "let _ = thread_named(\"supdb-seal\").spawn(|| {});",
    ] {
        let src = edited("src/db/zselect.rs", |t| {
            format!("{t}\nfn planted() {{\n    {line}\n}}\n")
        });
        let e = threads_check(&src).expect_err(line);
        assert!(e.contains("planted makes a thread"), "{line}: {e}");
    }
}

/// The library's named threads whose name does not begin as the store's do
/// (`common::panics::STORES`): a panic on one fails no run.
fn names_check(src: &BTreeMap<String, String>) -> Result<(), String> {
    let mut errs = Vec::new();
    let mut named = 0;
    let lib = |f: &str| f.ends_with(".rs") && f != "src/db/loom_models.rs";
    for (f, text) in src.iter().filter(|(f, _)| lib(f)) {
        let raw: Vec<&str> = text.lines().collect();
        for (i, l) in regions(text).iter().enumerate().filter(|(_, l)| !l.test) {
            let made =
                l.code.contains("thread::Builder::new()") || l.code.contains("start_thread(");
            let asked = l.code.contains(".store_thread(") || l.code.contains("thread_named(");
            // The makers under the callers' names, and a scope's threads,
            // whose panic is the panic of the thread that made them.
            let apart = [
                "Shared::store_thread",
                "thread_named",
                "StoreThread::spawn",
                "StoreThread::spawn_scoped",
                "start_thread",
                "on_threads",
            ]
            .contains(&&*l.scope);
            if !(made || asked) || apart {
                continue;
            }
            named += 1;
            // The name is on the line that makes the builder or, as rustfmt
            // breaks a chain or a call, on the next.
            let near = raw[i..raw.len().min(i + 2)].join(" ");
            let prefix = format!("\"{}", common::panics::STORES);
            // A test's name for a thread that stands for a store's.
            let stands_in = near.contains(&format!("\"{}\"", common::panics::ASKING));
            if !near.contains(&prefix) || stands_in {
                errs.push(format!(
                    "{f}:{}: {} makes a thread not named {}*",
                    i + 1,
                    l.scope,
                    common::panics::STORES
                ));
            }
        }
    }
    if named == 0 {
        errs.push("no thread the library names is found".into());
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(errs.join("\n"))
    }
}

/// Every thread the library names is named as the store's are, which is how
/// a panic on one is known for a store's (`src/db/tests/panics.rs`).
#[test]
fn every_thread_the_library_names_is_named_as_the_stores() {
    names_check(&sources(&root())).unwrap_or_else(|e| panic!("{e}"));
}

/// A thread by another name is found, made or asked for.
#[test]
fn a_thread_by_another_name_is_found() {
    for body in [
        "    let b = std::thread::Builder::new().name(\"other\".into());",
        "    let b = std::thread::Builder::new();",
        "    let b = shared.store_thread(\"other\", 1);",
        "    let b = thread_named(\"other\");",
        "    let b = thread_named(\"supdb-x\");",
        "    let b = crate::bytes::start_thread(\"other\", 1, || ());",
    ] {
        let src = edited("src/db/zselect.rs", |t| {
            format!("{t}\nfn planted_name() {{\n{body}\n}}\n")
        });
        let e = names_check(&src).expect_err(body);
        assert!(
            e.contains("planted_name makes a thread not named"),
            "{body}: {e}"
        );
    }
}

/// The asks of the standard library for this thread's name, by file and line,
/// which it answers with none on a thread of the store's: a test that asks it
/// whether it is on one is told no and passes. The system's name is
/// `common::panics::on`'s.
fn names_asked(src: &BTreeMap<String, String>) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    for (f, text) in src {
        let (s, line_of) = joined(&regions(text), true);
        let code: Vec<(usize, char)> = s.iter().copied().enumerate().collect();
        let code: Vec<_> = code
            .into_iter()
            .filter(|(_, c)| !c.is_whitespace())
            .collect();
        let ask: Vec<char> = "thread::current().name()".chars().collect();
        for w in code.windows(ask.len()) {
            if w.iter().map(|(_, c)| c).eq(&ask) {
                out.push((f.clone(), line_of[w[0].0] + 1));
            }
        }
    }
    out
}

/// The files that ask it of a thread the standard library made.
const NAMES_ASKED: &[&str] = &[
    // Of a thread a test made and named.
    "src/db/handle.rs",
    "tests/durable.rs",
    // The one that asks the system next.
    "src/db/tests/panics.rs",
];

#[test]
fn no_test_asks_the_standard_library_for_a_stores_threads_name() {
    let mut src = source_files(&root());
    src.extend(test_sources(&root()));
    let asked = names_asked(&src);
    for f in NAMES_ASKED {
        assert!(asked.iter().any(|(a, _)| a == f), "{f} asks no name");
    }
    let past: Vec<_> = asked
        .iter()
        .filter(|(f, _)| !NAMES_ASKED.contains(&&**f))
        .collect();
    assert!(past.is_empty(), "ask `common::panics::on`: {past:?}");
    let of = "fn planted() {\n    let _ = std::thread::current()\n        .name();\n}\n";
    src.insert("tests/planted.rs".into(), of.into());
    assert!(names_asked(&src).contains(&("tests/planted.rs".into(), 2)));
}

/// Every test binary has the watch for panics on the store's threads,
/// which comes with `tests/common`.
#[test]
fn every_test_binary_watches_the_stores_threads() {
    let mut n = 0;
    for e in std::fs::read_dir(root().join("tests")).unwrap() {
        let p = e.unwrap().path();
        if p.extension().is_some_and(|x| x == "rs") {
            n += 1;
            let text = std::fs::read_to_string(&p).unwrap();
            assert!(
                text.lines().any(|l| l.trim() == "mod common;"),
                "{} has no `mod common;`",
                p.display()
            );
        }
    }
    assert!(n > 0, "the test binaries are found");
}

/// Which panic the child of `a_panic_on_a_stores_thread_fails_the_run`
/// raises; without it the child does nothing.
const RED: &str = "SUPDB_TEST_RED_PANIC";

/// The child of the test below: a thread that panics and is not heard.
#[test]
fn a_thread_that_panics_unheard() {
    let Ok(red) = std::env::var(RED) else { return };
    let (name, words) = red.split_once('/').unwrap();
    let words = words.to_string();
    let b = std::thread::Builder::new();
    // One the standard library knows by no name, as it does a store's own.
    #[cfg(target_os = "linux")]
    if let Some(name) = name.strip_prefix("system:") {
        let name = std::ffi::CString::new(name).unwrap();
        let named = move || {
            // SAFETY: a C string, and this thread.
            unsafe { libc::pthread_setname_np(libc::pthread_self(), name.as_ptr()) };
            panic!("{words}")
        };
        let t: std::thread::JoinHandle<()> = b.spawn(named).unwrap();
        assert!(t.join().is_err(), "the thread panicked");
        return;
    }
    let t = b
        .name(name.into())
        .spawn(move || panic!("{words}"))
        .unwrap();
    assert!(t.join().is_err(), "the thread panicked");
}

/// A run whose every test passes ends with 101 where a thread of a store
/// panicked in it, and with 0 where the panic was one a test asked for or a
/// thread of the test's own.
#[test]
fn a_panic_on_a_stores_thread_fails_the_run() {
    let ran = |red: &str| {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["a_thread_that_panics_unheard", "--exact"])
            .env(RED, red)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(said.contains("1 passed"), "{red}: {said}");
        out.status.code()
    };
    assert_eq!(ran("supdb-red/a check of the store's"), Some(101));
    assert_eq!(ran("supdb-red/a test's panic of this thread"), Some(0));
    assert_eq!(ran("supdb-x/a check of the store's"), Some(0));
    assert_eq!(ran("red/a check of the test's"), Some(0));
    #[cfg(target_os = "linux")]
    for (red, code) in [
        ("system:supdb-red/a check of the store's", 101),
        ("system:supdb-red/a test's panic of this thread", 0),
        ("system:red/a check of the test's", 0),
    ] {
        assert_eq!(ran(red), Some(code), "{red}");
    }
}

/// The texts that say where the engine runs say what the library's own
/// refusals do (`src/lib.rs`): 64-bit machines alone.
#[test]
fn every_text_that_names_the_platform_says_64_bit() {
    for f in ["README.md", "docs/design.md", "docs/rust.md", "src/lib.rs"] {
        let text = std::fs::read_to_string(f).unwrap().replace("//!", " ");
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let said = text.matches("64-bit little-endian Unix").count();
        assert_eq!(said, 1, "{f}");
        assert_eq!(text.matches("little-endian Unix").count(), said, "{f}");
    }
}

// ---- the names a doc comment gives ----------------------------------------

/// Names that doc comments of src/ give and no code of the repository has:
/// other systems' own, and a formula's.
const NAMED_ELSEWHERE: &[&str] = &[
    // Linux: signals, limits, calls, sysctls and what `stat` files say.
    "SIGBUS",
    "RLIMIT_AS",
    "RLIMIT_MEMLOCK",
    "FS_IOC_ADD_ENCRYPTION_KEY",
    "FS_IOC_GET_ENCRYPTION_KEY_STATUS",
    "FS_IOC_GET_ENCRYPTION_POLICY_EX",
    "FS_IOC_REMOVE_ENCRYPTION_KEY",
    "FS_IOC_SET_ENCRYPTION_POLICY",
    "MEMBARRIER_CMD_PRIVATE_EXPEDITED",
    "MEMBARRIER_CMD_REGISTER_PRIVATE_EXPEDITED",
    "brk",
    "dirty_expire_centisecs",
    "dirty_writeback_centisecs",
    "force_page_cache_ra",
    "rss_huge",
    "wbt_lat_usec",
    // Instructions, tools, libraries and the browser's.
    "AtomicCell",
    "FileSystemSyncAccessHandle",
    "assert_not_impl_any",
    "ldapr",
    "ldar",
    "ldr",
    "multiprocessing",
    "static_assertions",
    "stlr",
    "strace",
    "xchg",
    // The terms of a formula its comment writes out.
    "C_build",
    "W_z",
    "crc_i",
    "n_i",
    "r_i",
    "start_i",
    "start_n",
];

/// How the line this part of the file begins at names it.
const OWN: &str = "the names a doc comment gives";

/// The words of every file of code under the repository but this part of this
/// one, whose list and fixtures would define what they name: a Rust file's
/// outside its comments, another's outside the lines that are one.
fn code_words(root: &Path) -> BTreeSet<String> {
    fn walk(dir: &Path, out: &mut BTreeSet<String>) {
        for e in std::fs::read_dir(dir).expect("a directory of the repository lists") {
            let p = e.expect("an entry").path();
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            if p.is_dir() {
                // What a build or a run left, and what no code is in.
                if !name.starts_with("target")
                    && !["node_modules", "runs", "data"].contains(&&*name)
                {
                    walk(&p, out);
                }
                continue;
            }
            // A file's own name is one too, as a module's or a binary's.
            let (stem, ext) = name.rsplit_once('.').unwrap_or((&name, ""));
            let mark = match ext {
                "rs" => "//",
                "c" | "cc" | "h" | "js" | "mjs" => "//",
                "sh" | "toml" | "yml" | "py" => "#",
                _ => continue,
            };
            out.insert(stem.to_string());
            let mut text = String::from_utf8_lossy(&std::fs::read(&p).unwrap()).into_owned();
            if p.ends_with("tests/source.rs") {
                let own = text
                    .find(&format!("// ---- {OWN} "))
                    .expect("this part begins");
                text.truncate(own);
            }
            for l in text.lines() {
                let l = l.trim_start();
                let code = if ext == "rs" {
                    l.split(" // ").next().unwrap_or("")
                } else {
                    l
                };
                if !l.starts_with(mark) && !l.starts_with("* ") {
                    let code: Vec<char> = code.chars().collect();
                    out.extend(words(&code).into_iter().map(|(_, w)| w));
                }
            }
        }
    }
    let mut out = BTreeSet::new();
    for d in [
        "src", "tests", "bench", "examples", "fuzz", "scripts", "ships", "supdev", "web",
    ] {
        walk(&root.join(d), &mut out);
    }
    let manifest = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
    let manifest: Vec<char> = manifest.chars().collect();
    out.extend(words(&manifest).into_iter().map(|(_, w)| w));
    out
}

/// The names between backticks in the doc comments of `text`, each with the
/// line its comment begins at: an identifier or a path of them, with a call's
/// parentheses or a macro's mark or neither. An example's code is no name.
fn doc_names(text: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let (mut doc, mut from, mut fenced) = (String::new(), 0, false);
    for (n, l) in text.lines().chain([""]).enumerate() {
        let l = l.trim_start();
        let Some(t) = l.strip_prefix("///").or_else(|| l.strip_prefix("//!")) else {
            for q in doc.split('`').skip(1).step_by(2) {
                let q = q.split_whitespace().collect::<Vec<_>>().join(" ");
                let bare = q.strip_suffix("()").or(q.strip_suffix('!')).unwrap_or(&q);
                let named = bare.split("::").all(|p| {
                    p.chars().all(is_word) && p.chars().next().is_some_and(|c| !c.is_numeric())
                });
                // A commit's id is a name of no code.
                let id = bare.len() > 6
                    && bare.chars().all(|c| c.is_ascii_hexdigit())
                    && bare.chars().any(|c| c.is_ascii_digit());
                if named && !id {
                    out.push((from, bare.to_string()));
                }
            }
            doc.clear();
            continue;
        };
        if doc.is_empty() {
            (from, fenced) = (n + 1, false);
        }
        if t.trim_start().starts_with("```") {
            fenced = !fenced;
        } else if !fenced {
            doc.push_str(t);
        }
        doc.push('\n');
    }
    out
}

/// Every name the doc comments of `src` give is in `code` or in `elsewhere`,
/// each part of a path; and `elsewhere` holds none that needs no place there.
fn check_doc_names(
    src: &BTreeMap<String, String>,
    code: &BTreeSet<String>,
    elsewhere: &[&str],
) -> Result<(), String> {
    let (mut bad, mut used, mut read) = (Vec::new(), BTreeSet::new(), 0);
    for (file, text) in src.iter().filter(|(f, _)| f.ends_with(".rs")) {
        for (line, name) in doc_names(text) {
            read += 1;
            for part in name.split("::").filter(|p| !code.contains(*p)) {
                match elsewhere.iter().find(|e| **e == part) {
                    Some(e) => drop(used.insert(*e)),
                    None => bad.push(format!(
                        "{file}: the doc comment at line {line} names `{name}`, and no code has \
                         `{part}`: name what the code has, or list another system's name in \
                         NAMED_ELSEWHERE"
                    )),
                }
            }
        }
    }
    for e in elsewhere.iter().filter(|e| !used.contains(*e)) {
        bad.push(format!(
            "NAMED_ELSEWHERE lists `{e}`, which no doc comment gives or the code has"
        ));
    }
    if read < 1_000 {
        bad.push(format!("{read} names read: the doc comments were not"));
    }
    if bad.is_empty() {
        Ok(())
    } else {
        Err(bad.join("\n"))
    }
}

#[test]
fn a_doc_comment_names_what_the_code_has() {
    let root = root();
    let (src, code) = (source_files(&root), code_words(&root));
    if let Err(e) = check_doc_names(&src, &code, NAMED_ELSEWHERE) {
        panic!("the names doc comments give:\n{e}");
    }
    // Red where a comment names what nothing has, a path's last part or its
    // first, across a line's end or not; where the list holds what it need
    // not; and not for a commit's id or an example's code.
    let with = |doc: &str| {
        let mut src = src.clone();
        src.get_mut("src/index.rs").unwrap().push_str(doc);
        check_doc_names(&src, &code, NAMED_ELSEWHERE)
    };
    for (doc, part) in [
        ("\n/// See `nothing_has_this()`.\n", "nothing_has_this"),
        ("\n/// See `Db::nothing_has_this`.\n", "nothing_has_this"),
        ("\n/// See `NothingHasThis::commit`.\n", "NothingHasThis"),
        (
            "\n/// See `Blob` and\n/// `nothing_has_that!`.\n",
            "nothing_has_that",
        ),
    ] {
        let e = with(doc).expect_err(doc);
        assert!(e.contains(&format!("no code has `{part}`")), "{e}");
        assert_eq!(e.lines().count(), 1, "{e}");
    }
    for doc in [
        "\n/// At `0f1e2d3c`, and `a + nothing_adds_this`.\n",
        "\n/// ```\n/// let s = `nothing_has_this`;\n/// ```\n",
        "\n// See `nothing_has_this`.\n",
    ] {
        assert_eq!(with(doc), Ok(()), "{doc}");
    }
    let mut more = NAMED_ELSEWHERE.to_vec();
    more.push("commit");
    let e = check_doc_names(&src, &code, &more).unwrap_err();
    assert!(e.contains("NAMED_ELSEWHERE lists `commit`"), "{e}");
}
