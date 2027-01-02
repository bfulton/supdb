# Security

## Reporting a vulnerability

Report it privately, through GitHub: the repository's **Security** tab,
**Report a vulnerability**
(<https://github.com/bfulton/supdb/security/advisories/new>). Please do not
open a public issue for it.

A useful report says which commit or release it is of, what an attacker
controls (a file of the store, a key or value, the browser reader's input),
and what they get from it. A store or an input that shows it is best.

## What is in scope

- Memory unsafety reachable from the public API, from a store whose files
  were altered, or from an object handed to the browser reader. Accidental
  damage in a store's files is answered with an error, within
  [what is checked](#what-is-checked). In a store in the clear, files altered
  by someone who recomputes the checksums may be answered with other data, or
  without a key the store holds and with no error, but never with undefined
  behaviour. A store under a cipher never takes altered bytes as its own.
- A store under a cipher that leaves plaintext on the device, reuses a
  nonce, makes a key that can be guessed, or takes altered ciphertext as its
  own. The store draws its keys from the system's generator, one for itself, one
  for each segment and the files built from it, and one for each log file, and
  derives others by HKDF-SHA-256. That code is the crate's own (`src/crypt.rs`),
  held to the vectors of FIPS 180-4, RFC 4231 and RFC 5869, and is in scope.
  [docs/encryption.md](docs/encryption.md) says what the envelope protects, from
  whom, and what it does not.

## What is not

- The cipher itself and your own key, which you supply. The crate ships no
  cipher.
- Access control between users of one store. A process that can open the
  directory can read and change what is in it, and
  [docs/rust.md](docs/rust.md#who-can-read-a-stores-files) says who that is.

## What is protected

[docs/encryption.md](docs/encryption.md) has the detail of each.

| | someone who reads the files | someone who changes them |
|---|---|---|
| a store in the clear | reads everything | is caught where the change is an accident, but for damage to the last sync's commits, or to a commit and everything written after it, which reads as a torn write; not where the checksums were made again |
| under the kernel's key | sees sizes, times and how many files there are; between two looks at the device, which blocks changed. Reads everything while the kernel holds the key | as in the clear: the kernel's encryption authenticates nothing |
| under a cipher | sees sizes, times and how many files there are, the size of each commit, how many records the store has taken and manifests it has published, the store's id and the key's | is refused where the byte is decrypted; at the log's end, and with no mark, a cut is read as a torn write |
| an encrypted segment | sees its length and its key's id | is refused; an older envelope of the same name is not |

## What is checked

- **In the clear:** a CRC-32C over the key index of each segment, at the open,
  or piece by piece at the first read of each under `KeyCheck::AtFirstRead`;
  over each data block, at the first read that reaches it after an open and not
  each time the kernel reads its page in again; over each page of a form file;
  and over the log and the manifest. `KeyCheck::Never` leaves out the first and
  `SegmentOptions::checksums` off the second. Damage among the commits of the
  last sync, or that takes a commit and everything written after it, reads as
  the log's end ([Damage](docs/rust.md#damage)), and a media error under a
  mapped read ends the process with `SIGBUS`.
- **Under a cipher:** a tag over every chunk of a segment and of the files built
  from it, over each record of the log and over the manifest, checked where the
  bytes are decrypted, before anything reads them. The headers of the log's
  pages are under a checksum alone.
- **In the browser:** the same checksums, and the tags of an encrypted object at
  the fetch. What the browser then stores is plaintext, under the checksums
  alone.

## What a program that embeds it must do

- Leave a store's files to the store while it is open. Replace a segment that
  another process maps by renaming a new file over it, never by writing into
  it: a mapped file cut short ends the process that reads it.
- Keep the keys, and under a cipher keep a mark outside the store
  (`Db::cipher_mark`). Without one, an older copy of the store put back in its
  place is not noticed.
- Turn swap off or encrypt it, where plaintext in memory must not reach the
  disk.
- Give the browser read-only credentials that expire within the session, for
  the one object.
- Build the browser's module, serve it from an origin you control, and give its
  hash as a Subresource Integrity string: `integrity` in the worker's `open`
  message, or `fetch(url, { integrity })` where the page fetches the module.
  Without it nothing checks the module.

## What is known and not fixed

- **A store or a segment that somebody else wrote.** In the clear its checksums
  prove nothing about who wrote it. Tests alter files under recomputed
  checksums (`tests/forged.rs`) and do not reach every structure yet, so open
  only files whose writer you trust, or an envelope that opens under your key.
- **A process copied while it runs under a cipher**, as by a snapshot of its
  virtual machine resumed twice, can seal two commits under one nonce on a
  kernel before Linux 6.11, where the hypervisor gives no word of the copy, or
  before the kernel has heard it
  ([What is not detected](docs/encryption.md#what-is-not-detected)).
- **Changing your key revokes nothing.** Whoever holds the old key and an
  earlier copy of the marker still reads the store.

[ROADMAP.md](ROADMAP.md), *Encryption*, has the work that is open.

## Supported versions

Fixes land on `main` and in the next release.
