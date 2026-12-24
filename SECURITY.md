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
  damage in a store's files is answered with an error, but for damage to the
  last sync's commits, or to a commit and everything after it, which reads
  as a torn write, and for a media error under a mapped read, which ends the
  process with `SIGBUS`. In a store in the clear, files altered by someone who
  recomputes the checksums may be answered with other data, or without a key
  the store holds and with no error, but never with undefined behaviour.
- A store under a cipher that leaves plaintext on the device, reuses a
  nonce, or takes altered ciphertext as its own.
  [docs/encryption.md](docs/encryption.md) says what the envelope protects,
  from whom, and what it does not.

## What is not

- The cipher itself. The crate defines the envelope and takes the cipher
  and your key from its caller. The store draws its own keys from the
  system's generator.
- Access control between users of one store. A process that can open the
  directory can read and change what is in it, and
  [docs/rust.md](docs/rust.md#who-can-read-a-stores-files) says who that is.

## Supported versions

Fixes land on `main` and in the next release.
