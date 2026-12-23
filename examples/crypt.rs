//! Encrypt a finished supdb file, or decrypt one, under AES-256-GCM.
//!
//! ```sh
//! cargo run --release --example crypt -- encrypt KEYFILE IN OUT
//! cargo run --release --example crypt -- decrypt KEYFILE IN OUT
//! cargo run --release --example crypt -- header IN
//! ```
//!
//! `KEYFILE` holds the key and nothing else: 32 bytes, as they are. `supdb`
//! ships no cipher; `Gcm` below is the whole of what a caller writes to give
//! it one, here over `ring`'s AES-GCM. Reading an encrypted file in place,
//! without a decrypted copy, is `Blob::open(Encrypted::open(src, key)?)`.
//!
//! `OUT` is written under a temporary name, synced and renamed into place,
//! since a reader may hold the file it replaces open.

use ring::aead::{Aad, LessSafeKey, Nonce, Tag, UnboundKey, AES_256_GCM};
use std::io::{Error, ErrorKind, Result, Write};
use std::path::Path;
use supdb::crypt::{self, Aead, EncryptOptions, Encrypted, Header, NONCE, TAG};
use supdb::{Bytes, MmapBytes};

struct Gcm(LessSafeKey);

impl Aead for Gcm {
    fn encrypt(&self, nonce: &[u8; NONCE], aad: &[u8], buf: &mut [u8]) -> [u8; TAG] {
        let nonce = Nonce::assume_unique_for_key(*nonce);
        let tag = self
            .0
            .seal_in_place_separate_tag(nonce, Aad::from(aad), buf)
            .expect("a chunk is far under the cipher's limit");
        tag.as_ref().try_into().expect("a sixteen-byte tag")
    }
    fn decrypt(&self, nonce: &[u8; NONCE], aad: &[u8], buf: &mut [u8], tag: &[u8; TAG]) -> bool {
        let nonce = Nonce::assume_unique_for_key(*nonce);
        self.0
            .open_in_place_separate_tag(nonce, Aad::from(aad), Tag::from(*tag), buf, 0..)
            .is_ok()
    }
}

fn key(path: &Path) -> Result<Gcm> {
    let raw = std::fs::read(path)?;
    let key: &[u8; 32] = raw.as_slice().try_into().map_err(|_| {
        Error::new(
            ErrorKind::InvalidInput,
            format!("{} holds {} bytes; a key is 32", path.display(), raw.len()),
        )
    })?;
    Ok(Gcm(LessSafeKey::new(
        UnboundKey::new(&AES_256_GCM, key).expect("a 32-byte key"),
    )))
}

/// Write `out` whole or not at all: a temporary name beside it, synced,
/// then renamed over it. On a failure the temporary name is removed: what
/// a decryption wrote there before a chunk failed its check is verified
/// plaintext of a file that did not verify whole.
fn publish(out: &Path, write: impl FnOnce(&mut std::fs::File) -> Result<()>) -> Result<()> {
    let mut name = out
        .file_name()
        .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "OUT names no file"))?
        .to_os_string();
    name.push(format!(".tmp-{}", std::process::id()));
    let tmp = out.with_file_name(name);
    // Made new or refused, before the clean-up below can reach it: a file
    // that stands under the name is somebody else's, the mapped input
    // perhaps, and is neither cut short nor removed.
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)?;
    let done = (|| {
        write(&mut f)?;
        f.sync_all()?;
        std::fs::rename(&tmp, out)
    })();
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    done
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        ["encrypt", keyfile, input, output] => {
            let (aead, src) = (key(Path::new(keyfile))?, unsafe {
                MmapBytes::open(Path::new(input))
            }?);
            publish(Path::new(output), |f| {
                let h = crypt::encrypt(&src, f, &aead, &EncryptOptions::default())?;
                println!("{} bytes in {} chunks", h.stored_len(), h.chunks());
                Ok(())
            })
        }
        ["decrypt", keyfile, input, output] => {
            let src = Encrypted::open(
                unsafe { MmapBytes::open(Path::new(input)) }?,
                key(Path::new(keyfile))?,
            )?;
            publish(Path::new(output), |f| {
                let mut buf = vec![0u8; 1 << 20];
                let mut at = 0;
                while at < src.len() {
                    let n = buf.len().min((src.len() - at) as usize);
                    src.read_at(at, &mut buf[..n])?;
                    f.write_all(&buf[..n])?;
                    at += n as u64;
                }
                println!("{at} bytes");
                Ok(())
            })
        }
        ["header", input] => {
            let h = Header::read(&unsafe { MmapBytes::open(Path::new(input)) }?)?;
            println!(
                "plaintext {} bytes, chunks of {}, key id {:#x}, id {}",
                h.plain_len(),
                h.chunk_len(),
                h.key_id(),
                h.id()
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>()
            );
            Ok(())
        }
        _ => {
            eprintln!("usage: crypt encrypt|decrypt KEYFILE IN OUT\n       crypt header IN");
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> std::path::PathBuf {
        let d =
            std::env::temp_dir().join(format!("supdb-next-crypt-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn names(d: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn a_file_beside_the_output_is_neither_cut_nor_removed() {
        let d = dir("beside");
        // The input of `encrypt KEY day.tmp day.sup`, and an output that
        // ends in `.tmp` itself.
        let (input, tmp_out) = (d.join("day.tmp"), d.join("x.tmp"));
        std::fs::write(&input, b"the input").unwrap();
        std::fs::write(&tmp_out, b"the file before").unwrap();
        let out = d.join("day.sup");
        publish(&out, |f| f.write_all(&std::fs::read(&input)?)).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), b"the input");
        let failing = |f: &mut std::fs::File| {
            f.write_all(b"half")?;
            Err(Error::other("a chunk that fails"))
        };
        for o in [&out, &tmp_out] {
            assert!(publish(o, failing).is_err());
        }
        assert_eq!(std::fs::read(&input).unwrap(), b"the input");
        assert_eq!(std::fs::read(&out).unwrap(), b"the input");
        assert_eq!(std::fs::read(&tmp_out).unwrap(), b"the file before");
        assert_eq!(names(&d), ["day.sup", "day.tmp", "x.tmp"]);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_file_under_the_temporary_name_is_refused_and_stands() {
        let d = dir("taken");
        let taken = d.join(format!("day.sup.tmp-{}", std::process::id()));
        std::fs::write(&taken, b"somebody else's").unwrap();
        let e = publish(&d.join("day.sup"), |_| Ok(())).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&taken).unwrap(), b"somebody else's");
        std::fs::remove_dir_all(&d).unwrap();
    }
}
