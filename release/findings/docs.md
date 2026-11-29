# The docs pass: what it found beside the docs

Branch `claude/supdb-pretag-docs`, off `1701c3f`. Found while the docs were
read against the code at head; none of it is changed here, since each is
code, a check or another session's passage.

## Code

- **`SegmentWriter::last_value` is written and never read.** Its reader,
  `last_value_at`, went with `Options::direct_table_refs`; five sites still
  assign it. Its doc now says only what it holds.
- **`bench/src/run.rs` lists the counters `hot_starts` and
  `hot_copy_starts`**, which nothing emits since `Db::hot_starts` went;
  the comment beside them still names that function.
- **`tests/fences.rs` no longer holds the merge's two key sources to the
  same bytes** (the ledger: the test lost its off half). `docs/engine.md`
  said it did; the sentence is past tense now, without the claim.

## Checks

- **`cargo doc` with warnings denied was red at `1701c3f`**, nine links
  from public docs to private items (`zselect`, `zpages`, `zlz4`,
  `vault`), and no group of `scripts/check.sh` runs rustdoc: `lint` is
  clippy and the format. The links are unlinked on this branch; the gate
  still has no rustdoc check, so the next one goes unseen the same way.

## Docs left as they are

- `docs/zpages-design.md` and `docs/runs-form-design.md` name removed
  options and arms. Both are registered designs pinned to the trunk they
  were written against, and both say the engine's docs are current where
  they differ, so their names are left as written.
- `docs/engine.md` keeps removed arm names inside quoted citation
  commands (121 lines), each of which reproduces its measurement at the
  commit it ran at.

## Not done

- **M6's test under a kernel key.** The refusal under a cipher is held
  (`tests/cipher.rs::a_checkpoint_under_a_cipher_is_refused_and_nothing_changes`,
  its mutant red). The same under `Encryption::Kernel` needs the fscrypt
  set (`scripts/check.sh fscrypt`, a filesystem that can encrypt), which
  this container does not make; not written, since a test not run is not
  believed.
