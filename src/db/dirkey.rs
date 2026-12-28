//! A store's directory under a key, encrypted by the kernel.
//!
//! A live store reads by lending from its files' mappings, and the page
//! cache is what holds those bytes: the kernel pages a file in and out
//! under the store, and the engine's reads, its advice and its accounting
//! out of core all rest on that. Encryption the engine did itself would put
//! every byte it reads into memory of its own instead, decrypted there and
//! not the kernel's to reclaim, which is a different engine. So a live
//! store under a key asks the kernel: Linux's file encryption (`fscrypt`)
//! takes a key and a policy on a directory, and from then on every file
//! made in it is ciphertext on the device and plaintext in the page cache.
//! Nothing on a read path changes. A page is decrypted once, where the
//! kernel reads it in, and encrypted where it is written back.
//!
//! What a store does with a key (`Encryption::Kernel`):
//!
//! - `Db::create` hands the kernel the key and sets the policy on the
//!   store's directory before it writes anything into it. A directory that
//!   cannot be encrypted -- a filesystem without the feature, a kernel
//!   without it, another platform -- is refused, and nothing is written: a
//!   store asked for a key never writes plaintext.
//! - `Db::open` hands the kernel the key and holds the directory's policy
//!   to it: a directory that is not encrypted, or is under another key, is
//!   refused before anything is read or written, and a key that is not the
//!   directory's is not handed over at all.
//! - `Db::open` with no key opens an encrypted store while the kernel holds
//!   its key, and refuses one it does not, by name: the files' names are
//!   themselves encrypted, and a store read without them would look empty.
//!
//! What the kernel's encryption is and is not:
//!
//! - File contents and file names are encrypted (AES-256-XTS and
//!   AES-256-CTS, a key a file derived from the one given). Sizes, times
//!   and the number of files are not.
//! - It is not authenticated. A changed block decrypts to garbage, which
//!   the engine's checksums refuse as they refuse any damage; it is not a
//!   proof against someone who can write the device.
//! - It protects the device: a disk taken, a backup of it, a block the
//!   filesystem freed. While the kernel holds the key, the files read as
//!   plaintext to whoever the filesystem's permissions let read them, this
//!   process or another. `lock` gives the key up.
//! - It is Linux's, on a filesystem that has it (ext4 and f2fs with their
//!   `encrypt` feature on, `tune2fs -O encrypt` for ext4). A segment
//!   published elsewhere takes `crate::crypt`'s envelope instead, which is
//!   the engine's own and goes where the file goes.
//!
//! The key is the caller's, 32 bytes. The kernel names it by an identifier
//! it derives from the key, the policy on the directory holds that
//! identifier, and that is how a wrong key is told from the right one
//! without either being stored.

// The door (scripts/door/clippy.toml, tests/data/door.txt): the kernel-key requests on directory
// descriptors.
#![allow(clippy::disallowed_methods, clippy::disallowed_types)]

use std::io::{Error, ErrorKind, Result};
use std::path::Path;

/// The key a store's directory is encrypted under.
///
/// Thirty-two bytes, the caller's to make and to keep: lose it and the
/// store is lost. It is zeroed where a copy of it is dropped.
#[derive(Clone)]
pub struct DirKey([u8; 32]);

impl DirKey {
    /// The key of these bytes. They should be random: nothing here
    /// strengthens a password.
    pub fn new(raw: [u8; 32]) -> DirKey {
        DirKey(raw)
    }
}

impl Drop for DirKey {
    fn drop(&mut self) {
        for b in self.0.iter_mut() {
            // SAFETY: a write through a reference to a byte this value
            // owns; volatile so that it is not taken for a dead store.
            unsafe { std::ptr::write_volatile(b, 0) };
        }
    }
}

impl std::fmt::Debug for DirKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DirKey(..)")
    }
}

/// What the kernel says of a directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirState {
    /// Not encrypted: no policy on it, or a filesystem or a platform that
    /// has none to give.
    Plain,
    /// Encrypted, and the kernel holds its key: files read and write.
    Unlocked,
    /// Encrypted, and the kernel does not hold its key.
    Locked,
}

/// The refusal of what the kernel, the filesystem or the platform does not
/// do.
fn refused(dir: &Path, why: &str) -> Error {
    Error::new(
        ErrorKind::Unsupported,
        format!("supdb: the store at {}: {why}", dir.display()),
    )
}

/// The refusal of a key that does not fit the directory: another's, none,
/// or one for a directory in the clear (`crate::ErrorKind::WrongKey`).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn wrong_key(dir: &Path, why: &str) -> Error {
    Error::new(
        ErrorKind::PermissionDenied,
        format!("supdb: the store at {}: {why}", dir.display()),
    )
}

/// The identifier the kernel names `key` by in a policy: the first sixteen
/// bytes of HKDF-SHA512 of it, with no salt and the info the kernel gives
/// its first use (`fscrypt`, a zero, 1). Derived here so that a key is told
/// from the directory's before the kernel is handed it.
#[cfg(target_os = "linux")]
fn identifier(key: &DirKey) -> [u8; 16] {
    let mut prk = sha512::hmac(&[0; 64], &key.0);
    let mut okm = sha512::hmac(&prk, b"fscrypt\0\x01\x01");
    let id = std::array::from_fn(|i| okm[i]);
    sha512::wipe(&mut prk);
    sha512::wipe(&mut okm);
    id
}

/// HMAC-SHA512 of a short message (FIPS 180-4, RFC 2104): what `identifier`
/// asks, and nothing else of the store's.
#[cfg(target_os = "linux")]
mod sha512 {
    const IV: [u64; 8] = [
        0x6a09_e667_f3bc_c908,
        0xbb67_ae85_84ca_a73b,
        0x3c6e_f372_fe94_f82b,
        0xa54f_f53a_5f1d_36f1,
        0x510e_527f_ade6_82d1,
        0x9b05_688c_2b3e_6c1f,
        0x1f83_d9ab_fb41_bd6b,
        0x5be0_cd19_137e_2179,
    ];
    const K: [u64; 80] = [
        0x428a_2f98_d728_ae22,
        0x7137_4491_23ef_65cd,
        0xb5c0_fbcf_ec4d_3b2f,
        0xe9b5_dba5_8189_dbbc,
        0x3956_c25b_f348_b538,
        0x59f1_11f1_b605_d019,
        0x923f_82a4_af19_4f9b,
        0xab1c_5ed5_da6d_8118,
        0xd807_aa98_a303_0242,
        0x1283_5b01_4570_6fbe,
        0x2431_85be_4ee4_b28c,
        0x550c_7dc3_d5ff_b4e2,
        0x72be_5d74_f27b_896f,
        0x80de_b1fe_3b16_96b1,
        0x9bdc_06a7_25c7_1235,
        0xc19b_f174_cf69_2694,
        0xe49b_69c1_9ef1_4ad2,
        0xefbe_4786_384f_25e3,
        0x0fc1_9dc6_8b8c_d5b5,
        0x240c_a1cc_77ac_9c65,
        0x2de9_2c6f_592b_0275,
        0x4a74_84aa_6ea6_e483,
        0x5cb0_a9dc_bd41_fbd4,
        0x76f9_88da_8311_53b5,
        0x983e_5152_ee66_dfab,
        0xa831_c66d_2db4_3210,
        0xb003_27c8_98fb_213f,
        0xbf59_7fc7_beef_0ee4,
        0xc6e0_0bf3_3da8_8fc2,
        0xd5a7_9147_930a_a725,
        0x06ca_6351_e003_826f,
        0x1429_2967_0a0e_6e70,
        0x27b7_0a85_46d2_2ffc,
        0x2e1b_2138_5c26_c926,
        0x4d2c_6dfc_5ac4_2aed,
        0x5338_0d13_9d95_b3df,
        0x650a_7354_8baf_63de,
        0x766a_0abb_3c77_b2a8,
        0x81c2_c92e_47ed_aee6,
        0x9272_2c85_1482_353b,
        0xa2bf_e8a1_4cf1_0364,
        0xa81a_664b_bc42_3001,
        0xc24b_8b70_d0f8_9791,
        0xc76c_51a3_0654_be30,
        0xd192_e819_d6ef_5218,
        0xd699_0624_5565_a910,
        0xf40e_3585_5771_202a,
        0x106a_a070_32bb_d1b8,
        0x19a4_c116_b8d2_d0c8,
        0x1e37_6c08_5141_ab53,
        0x2748_774c_df8e_eb99,
        0x34b0_bcb5_e19b_48a8,
        0x391c_0cb3_c5c9_5a63,
        0x4ed8_aa4a_e341_8acb,
        0x5b9c_ca4f_7763_e373,
        0x682e_6ff3_d6b2_b8a3,
        0x748f_82ee_5def_b2fc,
        0x78a5_636f_4317_2f60,
        0x84c8_7814_a1f0_ab72,
        0x8cc7_0208_1a64_39ec,
        0x90be_fffa_2363_1e28,
        0xa450_6ceb_de82_bde9,
        0xbef9_a3f7_b2c6_7915,
        0xc671_78f2_e372_532b,
        0xca27_3ece_ea26_619c,
        0xd186_b8c7_21c0_c207,
        0xeada_7dd6_cde0_eb1e,
        0xf57d_4f7f_ee6e_d178,
        0x06f0_67aa_7217_6fba,
        0x0a63_7dc5_a2c8_98a6,
        0x113f_9804_bef9_0dae,
        0x1b71_0b35_131c_471b,
        0x28db_77f5_2304_7d84,
        0x32ca_ab7b_40c7_2493,
        0x3c9e_be0a_15c9_bebc,
        0x431d_67c4_9c10_0d4c,
        0x4cc5_d4be_cb3e_42b6,
        0x597f_299c_fc65_7e2a,
        0x5fcb_6fab_3ad6_faec,
        0x6c44_198c_4a47_5817,
    ];

    /// Zeroes over what a key was in.
    pub(super) fn wipe<T: Copy + Default>(words: &mut [T]) {
        for w in words {
            // SAFETY: a write through a reference to a word of the
            // caller's; volatile so that it is not taken for a dead store.
            unsafe { std::ptr::write_volatile(w, T::default()) };
        }
    }

    fn compress(h: &mut [u64; 8], block: &[u8; 128]) {
        let mut w = [0u64; 80];
        for (w, b) in w.iter_mut().zip(block.as_chunks::<8>().0) {
            *w = u64::from_be_bytes(*b);
        }
        for i in 16..80 {
            let (a, b) = (w[i - 15], w[i - 2]);
            let s0 = a.rotate_right(1) ^ a.rotate_right(8) ^ (a >> 7);
            let s1 = b.rotate_right(19) ^ b.rotate_right(61) ^ (b >> 6);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let mut v = *h;
        for (k, w) in K.iter().zip(&w) {
            let [a, b, c, d, e, f, g, x] = v;
            let s1 = e.rotate_right(14) ^ e.rotate_right(18) ^ e.rotate_right(41);
            let t1 = x
                .wrapping_add(s1)
                .wrapping_add((e & f) ^ (!e & g))
                .wrapping_add(*k)
                .wrapping_add(*w);
            let s0 = a.rotate_right(28) ^ a.rotate_right(34) ^ a.rotate_right(39);
            let t2 = s0.wrapping_add((a & b) ^ (a & c) ^ (b & c));
            v = [t1.wrapping_add(t2), a, b, c, d.wrapping_add(t1), e, f, g];
        }
        for (h, v) in h.iter_mut().zip(v) {
            *h = h.wrapping_add(v);
        }
        wipe(&mut w);
        wipe(&mut v);
    }

    /// The digest of a whole block and a message shorter than the padding
    /// leaves of a second one.
    fn digest(block: &[u8; 128], msg: &[u8]) -> [u8; 64] {
        assert!(msg.len() < 112, "a message of more than a block");
        let mut h = IV;
        compress(&mut h, block);
        let mut last = [0u8; 128];
        last[..msg.len()].copy_from_slice(msg);
        last[msg.len()] = 0x80;
        last[120..].copy_from_slice(&((128 + msg.len() as u64) * 8).to_be_bytes());
        compress(&mut h, &last);
        let out = std::array::from_fn(|i| h[i / 8].to_be_bytes()[i % 8]);
        wipe(&mut last);
        wipe(&mut h);
        out
    }

    /// HMAC-SHA512 of `msg` under a key of a block at most.
    pub(super) fn hmac(key: &[u8], msg: &[u8]) -> [u8; 64] {
        let pad = |with: u8| -> [u8; 128] {
            std::array::from_fn(|i| key.get(i).copied().unwrap_or(0) ^ with)
        };
        let (mut inner, mut outer) = (pad(0x36), pad(0x5c));
        let mut d = digest(&inner, msg);
        let out = digest(&outer, &d);
        wipe(&mut inner);
        wipe(&mut outer);
        wipe(&mut d);
        out
    }
}

#[cfg(target_os = "linux")]
mod sys {
    //! The kernel's interface, as `linux/fscrypt.h` has it. Five requests
    //! on a descriptor of the directory, each a fixed struct.
    use super::{DirKey, DirState};
    use std::io::{Error, Result};
    use std::os::fd::AsRawFd;
    use std::path::Path;

    /// `_IOC(dir, 'f', nr, size)`: the request numbers below are these, so
    /// that the sizes they carry are written where the structs are.
    const fn ioc(dir: u64, nr: u64, size: u64) -> u64 {
        (dir << 30) | (size << 16) | ((b'f' as u64) << 8) | nr
    }
    const READ: u64 = 2;
    const READ_WRITE: u64 = 3;
    /// `FS_IOC_SET_ENCRYPTION_POLICY`: numbered by the first policy
    /// struct's twelve bytes, and given the second's twenty-four.
    const SET_POLICY: u64 = ioc(READ, 19, 12);
    /// `FS_IOC_GET_ENCRYPTION_POLICY_EX`.
    const GET_POLICY_EX: u64 = ioc(READ_WRITE, 22, 9);
    /// `FS_IOC_ADD_ENCRYPTION_KEY`.
    const ADD_KEY: u64 = ioc(READ_WRITE, 23, 80);
    /// `FS_IOC_REMOVE_ENCRYPTION_KEY`.
    const REMOVE_KEY: u64 = ioc(READ_WRITE, 24, 64);
    /// `FS_IOC_GET_ENCRYPTION_KEY_STATUS`.
    const KEY_STATUS: u64 = ioc(READ_WRITE, 26, 128);

    const POLICY_V2: u8 = 2;
    const MODE_AES_256_XTS: u8 = 1;
    const MODE_AES_256_CTS: u8 = 4;
    /// File names padded to 32 bytes, the most the policy offers: a name's
    /// length is what a listing of a locked directory still shows.
    const FLAGS_PAD_32: u8 = 3;
    const SPEC_IDENTIFIER: u32 = 2;
    const STATUS_PRESENT: u32 = 2;
    const REMOVAL_FILES_BUSY: u32 = 1;
    const REMOVAL_OTHER_USERS: u32 = 2;

    /// `struct fscrypt_policy_v2`.
    #[repr(C)]
    #[derive(Clone, Copy, PartialEq, Eq)]
    struct PolicyV2 {
        version: u8,
        contents_mode: u8,
        filenames_mode: u8,
        flags: u8,
        log2_data_unit_size: u8,
        reserved: [u8; 3],
        identifier: [u8; 16],
    }

    /// `struct fscrypt_get_policy_ex_arg`, with room for a policy of the
    /// second version.
    #[repr(C)]
    struct GetPolicy {
        size: u64,
        policy: PolicyV2,
    }

    /// `struct fscrypt_key_specifier`.
    #[repr(C)]
    struct KeySpec {
        kind: u32,
        reserved: u32,
        /// The identifier in the first sixteen of the union's 32 bytes.
        identifier: [u8; 16],
        rest: [u8; 16],
    }

    /// `struct fscrypt_add_key_arg` with a 32-byte key after it.
    #[repr(C)]
    struct AddKey {
        spec: KeySpec,
        raw_size: u32,
        key_id: u32,
        reserved: [u32; 8],
        raw: [u8; 32],
    }

    /// `struct fscrypt_remove_key_arg`.
    #[repr(C)]
    struct RemoveKey {
        spec: KeySpec,
        removal_status_flags: u32,
        reserved: [u32; 5],
    }

    /// `struct fscrypt_get_key_status_arg`.
    #[repr(C)]
    struct KeyStatus {
        spec: KeySpec,
        reserved: [u32; 6],
        status: u32,
        status_flags: u32,
        user_count: u32,
        out_reserved: [u32; 13],
    }

    const _: () = assert!(std::mem::size_of::<PolicyV2>() == 24);
    const _: () = assert!(std::mem::size_of::<GetPolicy>() == 32);
    const _: () = assert!(std::mem::size_of::<AddKey>() == 80 + 32);
    const _: () = assert!(std::mem::size_of::<RemoveKey>() == 64);
    const _: () = assert!(std::mem::size_of::<KeyStatus>() == 128);

    fn spec(identifier: [u8; 16]) -> KeySpec {
        KeySpec {
            kind: SPEC_IDENTIFIER,
            reserved: 0,
            identifier,
            rest: [0; 16],
        }
    }

    /// One request on the directory, `arg` the struct the request names.
    fn ask<T>(dir: &std::fs::File, request: u64, arg: &mut T) -> Result<()> {
        // SAFETY: `arg` is the `repr(C)` struct `request` is defined to
        // read and write, as large as the request's number says or, for
        // the two that take a trailing array, as large as their own size
        // field says; the descriptor is open for the call.
        let rc = unsafe { libc::ioctl(dir.as_raw_fd(), request as _, arg as *mut T) };
        if rc == 0 {
            Ok(())
        } else {
            Err(Error::last_os_error())
        }
    }

    /// Whether the directory is encrypted, by the attribute a filesystem
    /// shows of it to anyone (`STATX_ATTR_ENCRYPTED`): what is asked where
    /// the kernel is not to be asked for the policy itself. Asked by the
    /// call's number, since a glibc before 2.28 has no `statx`, nor has the
    /// oldest `libc` the manifest takes, on musl.
    fn marked_encrypted(dir: &std::fs::File) -> Result<bool> {
        const STATX_TYPE: libc::c_uint = 1;
        const STATX_ATTR_ENCRYPTED: u64 = 0x800;
        /// Of the 32 words of `struct statx` the second is the attributes.
        const ATTRIBUTES: usize = 1;
        let mut st = [0u64; 32];
        // SAFETY: an open descriptor, a path of nothing but its end, which
        // `AT_EMPTY_PATH` reads as the descriptor's own file, and the 256
        // bytes the kernel answers in.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_statx,
                dir.as_raw_fd(),
                c"".as_ptr(),
                libc::AT_EMPTY_PATH,
                STATX_TYPE,
                st.as_mut_ptr(),
            )
        };
        if rc != 0 {
            return Err(Error::last_os_error());
        }
        Ok(st[ATTRIBUTES] & STATX_ATTR_ENCRYPTED != 0)
    }

    /// The directory's policy: `None` for a directory with none, and for a
    /// filesystem or a kernel with none to give. Where the request itself
    /// is refused -- by a kernel or a filesystem that says so its own way,
    /// or by a filter of the process's calls -- a directory whose
    /// attributes do not say it is encrypted has none, and one whose do is
    /// refused: its files cannot be told from another's.
    fn policy(dir: &std::fs::File, at: &Path) -> Result<Option<PolicyV2>> {
        let mut arg = GetPolicy {
            size: std::mem::size_of::<PolicyV2>() as u64,
            policy: PolicyV2 {
                version: 0,
                contents_mode: 0,
                filenames_mode: 0,
                flags: 0,
                log2_data_unit_size: 0,
                reserved: [0; 3],
                identifier: [0; 16],
            },
        };
        match ask(dir, GET_POLICY_EX, &mut arg) {
            Ok(()) => Ok(Some(arg.policy)),
            Err(e) if unasked(&e) => match marked_encrypted(dir) {
                Ok(false) => Ok(None),
                Ok(true) => Err(super::super::vault::context(
                    e,
                    "the directory is encrypted, and the kernel is not to be asked for its \
                     policy here",
                )),
                Err(_) => Err(e),
            },
            Err(e) => no_policy(e, at).map(|()| None),
        }
    }

    /// Whether `e` says that the kernel is not to be asked for a policy
    /// here, and nothing of the directory: `no_policy` reads the others.
    fn unasked(e: &Error) -> bool {
        let none = [libc::ENODATA, libc::EOPNOTSUPP, libc::ENOTTY];
        super::super::vault::not_here(e) && !e.raw_os_error().is_some_and(|c| none.contains(&c))
    }

    /// What the kernel's refusal to give the policy of the directory `at`
    /// says: that it has none, or why it is not known.
    pub(super) fn no_policy(e: Error, at: &Path) -> Result<()> {
        match e.raw_os_error() {
            // No policy on it; no encryption on this filesystem; no such
            // request here at all.
            Some(libc::ENODATA) | Some(libc::EOPNOTSUPP) | Some(libc::ENOTTY) => Ok(()),
            // A policy longer than version 2's, the longest asked for.
            Some(libc::EOVERFLOW) => Err(super::refused(
                at,
                "the directory's encryption policy is of a newer kind than this release reads",
            )),
            _ => Err(e),
        }
    }

    /// The key handed to the kernel, for the filesystem `dir` is on: its
    /// identifier. Handing over a key the kernel already holds is the same
    /// answer: it keeps one claim a user, and no count of them.
    fn add(dir: &std::fs::File, key: &DirKey) -> Result<[u8; 16]> {
        let mut arg = AddKey {
            spec: spec([0; 16]),
            raw_size: 32,
            key_id: 0,
            reserved: [0; 8],
            raw: key.0,
        };
        let r = ask(dir, ADD_KEY, &mut arg);
        // The copy handed over, whatever the answer.
        for b in arg.raw.iter_mut() {
            // SAFETY: a write through a reference to a byte of a local.
            unsafe { std::ptr::write_volatile(b, 0) };
        }
        r.map(|()| {
            debug_assert_eq!(arg.spec.identifier, super::identifier(key));
            arg.spec.identifier
        })
    }

    /// The key given up for this user, whoever of the user's opened a store
    /// under it, so this is `lock`'s alone: a refused `create` or `open`
    /// that gave its key up would take it from a store open under it.
    /// `false` where files under the key are still open, and the key is
    /// forgotten all the same, so that no other can be opened or made; or
    /// where another user handed it over too, and it is held for them.
    fn remove(dir: &std::fs::File, identifier: [u8; 16]) -> Result<bool> {
        let mut arg = RemoveKey {
            spec: spec(identifier),
            removal_status_flags: 0,
            reserved: [0; 5],
        };
        match ask(dir, REMOVE_KEY, &mut arg) {
            Ok(()) => {
                Ok(arg.removal_status_flags & (REMOVAL_FILES_BUSY | REMOVAL_OTHER_USERS) == 0)
            }
            // Not held at all is given up already.
            Err(e) if e.raw_os_error() == Some(libc::ENOKEY) => Ok(true),
            Err(e) => Err(e),
        }
    }

    /// Whether the kernel holds the key and has not been told to forget it.
    fn held(dir: &std::fs::File, identifier: [u8; 16]) -> Result<bool> {
        let mut arg = KeyStatus {
            spec: spec(identifier),
            reserved: [0; 6],
            status: 0,
            status_flags: 0,
            user_count: 0,
            out_reserved: [0; 13],
        };
        ask(dir, KEY_STATUS, &mut arg)?;
        Ok(arg.status == STATUS_PRESENT)
    }

    fn ours(identifier: [u8; 16]) -> PolicyV2 {
        PolicyV2 {
            version: POLICY_V2,
            contents_mode: MODE_AES_256_XTS,
            filenames_mode: MODE_AES_256_CTS,
            flags: FLAGS_PAD_32,
            log2_data_unit_size: 0,
            reserved: [0; 3],
            identifier,
        }
    }

    fn why(e: &Error, doing: &str) -> String {
        let hint = match e.raw_os_error() {
            Some(libc::EOPNOTSUPP) | Some(libc::ENOTTY) => {
                ": this filesystem has no file encryption to ask for (ext4 and f2fs have it \
                 with their `encrypt` feature on)"
            }
            Some(libc::ENOTEMPTY) => ": a directory is given a key while it is empty",
            Some(libc::EEXIST) => {
                ": the directory is encrypted under another key or another policy"
            }
            _ => "",
        };
        format!("{doing}: {e}{hint}")
    }

    /// The answer to a step the kernel would not make for the store at
    /// `at`: a refusal where it says that the directory or its filesystem is
    /// not one it encrypts, and any other error as the system gave it, its
    /// code with it. A limit of the user's keys or a device's failure is no
    /// combination of options that another choice would cure.
    pub(super) fn not_made(e: Error, at: &Path, doing: &str) -> Error {
        let said = why(&e, doing);
        match e.raw_os_error() {
            Some(libc::EOPNOTSUPP | libc::ENOTTY | libc::ENOTEMPTY | libc::EEXIST) => {
                super::refused(at, &said)
            }
            _ => super::super::vault::context(
                e,
                &format!("supdb: the store at {}: {doing}", at.display()),
            ),
        }
    }

    pub fn state(dir: &Path) -> crate::Result<DirState> {
        let d =
            std::fs::File::open(dir).map_err(|e| super::super::vault::said(e, "opening", dir))?;
        Ok(match policy(&d, dir)? {
            None => DirState::Plain,
            // A policy of the first version names its key another way and
            // is none of ours; whether its key is held is the kernel's to
            // say when a file is opened.
            Some(p) if p.version != POLICY_V2 => DirState::Unlocked,
            Some(p) if held(&d, p.identifier)? => DirState::Unlocked,
            Some(_) => DirState::Locked,
        })
    }

    pub fn protect(dir: &Path, key: &DirKey) -> crate::Result<()> {
        let d =
            std::fs::File::open(dir).map_err(|e| super::super::vault::said(e, "opening", dir))?;
        let want = ours(super::identifier(key));
        let has = policy(&d, dir)?;
        // Told before the key is handed over: one that is not the
        // directory's never reaches the kernel.
        if has.is_some_and(|has| has != want) {
            return Err(crate::Error::from(super::wrong_key(
                dir,
                "the directory was not encrypted: it is encrypted under another key or another policy",
            )));
        }
        add(&d, key).map_err(|e| not_made(e, dir, "the kernel did not take the key"))?;
        if has.is_some() {
            return Ok(());
        }
        // The kernel sets a policy only under a key it holds, so a refusal
        // here leaves the key held (`lock`): given back, it would go from
        // under every store of the user's that is open under it.
        let mut arg = want;
        ask(&d, SET_POLICY, &mut arg)
            .map_err(|e| not_made(e, dir, "the directory was not encrypted").into())
    }

    /// The directory at `dir`, open, where it is encrypted under `key`, or
    /// the refusal: a key that is not the directory's is never handed over,
    /// nor given up.
    fn under(dir: &Path, key: &DirKey) -> crate::Result<std::fs::File> {
        let d =
            std::fs::File::open(dir).map_err(|e| super::super::vault::said(e, "opening", dir))?;
        let Some(has) = policy(&d, dir)? else {
            return Err(crate::Error::from(super::wrong_key(
                dir,
                "a key was given, and the directory is not encrypted",
            )));
        };
        if has != ours(super::identifier(key)) {
            return Err(crate::Error::from(super::wrong_key(
                dir,
                "the directory is encrypted under another key or another policy",
            )));
        }
        Ok(d)
    }

    pub fn unlock(dir: &Path, key: &DirKey) -> crate::Result<()> {
        let d = under(dir, key)?;
        add(&d, key).map_err(|e| not_made(e, dir, "the kernel did not take the key"))?;
        Ok(())
    }

    /// The root of the filesystem `dir` is on: the highest directory above
    /// it on the same device, or the nearest to that this process may open.
    ///
    /// A key is given up through a descriptor, and a directory under the
    /// key held open for the asking is a file under the key in use: asked
    /// through the store's own directory, the kernel answered that files
    /// were busy every time, the busy one being the question's. The root
    /// is the kernel's own advice for it.
    fn filesystem_root(dir: &Path) -> Result<std::fs::File> {
        use std::os::unix::fs::MetadataExt;
        let dir = dir.canonicalize()?;
        let dev = dir.metadata()?.dev();
        let mut root = None;
        for up in dir.ancestors().skip(1) {
            match up.metadata() {
                Ok(m) if m.dev() == dev => {
                    if let Ok(f) = std::fs::File::open(up) {
                        root = Some(f);
                    }
                }
                _ => break,
            }
        }
        match root {
            Some(f) => Ok(f),
            // A directory that is itself the root, or under nothing this
            // process may open.
            None => std::fs::File::open(&dir),
        }
    }

    pub fn lock(dir: &Path, key: &DirKey) -> crate::Result<bool> {
        // Closed before the key is given up (`filesystem_root`).
        drop(under(dir, key)?);
        let d = filesystem_root(dir)?;
        // Handed over first: of a key only another user has handed over,
        // the kernel answers that this one holds none, as it does of a key
        // nobody holds, and the two are told apart by a claim to give up. A
        // key not held before is held for the moment between the two.
        let identifier = add(&d, key)?;
        remove(&d, identifier).map_err(crate::Error::from)
    }
}

#[cfg(not(target_os = "linux"))]
mod sys {
    use super::{DirKey, DirState};
    use std::path::Path;

    const NONE: &str = "a key was given, and this platform has no directory encryption supdb can \
                        ask for (Linux's, on ext4 or f2fs)";

    pub fn state(_dir: &Path) -> crate::Result<DirState> {
        Ok(DirState::Plain)
    }
    pub fn protect(dir: &Path, _key: &DirKey) -> crate::Result<()> {
        Err(super::refused(dir, NONE).into())
    }
    pub fn unlock(dir: &Path, _key: &DirKey) -> crate::Result<()> {
        Err(super::refused(dir, NONE).into())
    }
    pub fn lock(dir: &Path, _key: &DirKey) -> crate::Result<bool> {
        Err(super::refused(dir, NONE).into())
    }
}

/// What the kernel says of the directory at `dir`.
pub fn state(dir: impl AsRef<Path>) -> crate::Result<DirState> {
    let dir = dir.as_ref();
    super::vault::takes_name(dir)?;
    sys::state(dir)
}

/// Give the key up: the kernel forgets it, and the store's files, their
/// names with them, are ciphertext to every process until a store is
/// opened under the key again. `true` once that is so.
///
/// `false` where it is not yet. Either a file under the key is open: a
/// store under it is open, in this process or another. The key is given up
/// all the same (`state` answers `Locked`): what is open reads and writes
/// on until it is closed, and that store's next new file is refused, which
/// it keeps as a failure until it is opened again. Or another user handed
/// the same key over, and the kernel holds it for them.
///
/// A key the directory is not under is refused
/// (`crate::ErrorKind::WrongKey`), as is any key for a directory in the
/// clear, and nothing is given up.
///
/// The key is held from the first `Db::create` or `Db::open` that hands it
/// over until this call. A store does not give it up at its close, nor a
/// `create` or an `open` that is refused after handing it over: the kernel
/// keeps no count of who asked, so the key would go from under every other
/// store of the user's that is open under it. The caller knows when the
/// last has closed.
pub fn lock(dir: impl AsRef<Path>, key: &DirKey) -> crate::Result<bool> {
    let dir = dir.as_ref();
    super::vault::takes_name(dir)?;
    sys::lock(dir, key)
}

/// `Db::create`'s half: the directory encrypted under the key, before
/// anything is written into it, or the refusal.
pub(crate) fn protect(dir: &Path, key: &DirKey) -> Result<()> {
    sys::protect(dir, key).map_err(std::io::Error::from)
}

/// `Db::open`'s half, with a key: the key handed over and the directory's
/// policy held to it, or the refusal.
pub(crate) fn unlock(dir: &Path, key: &DirKey) -> Result<()> {
    sys::unlock(dir, key).map_err(std::io::Error::from)
}

/// `Db::open`'s half, with no key: an encrypted directory whose key the
/// kernel does not hold is refused by name, since its files' names are
/// encrypted and it would otherwise open as a store of nothing.
pub(crate) fn refuse_locked(dir: &Path) -> Result<()> {
    match state(dir)? {
        DirState::Locked => Err(wrong_key(
            dir,
            "the directory is encrypted and its key is not held: open it with \
             `Encryption::Kernel`",
        )),
        DirState::Plain | DirState::Unlocked => Ok(()),
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// RFC 4231's first two cases.
    #[test]
    fn hmac_sha512_is_rfc_4231s() {
        assert_eq!(
            hex(&sha512::hmac(&[0x0b; 20], b"Hi There")),
            "87aa7cdea5ef619d4ff0b4241a1d6cb02379f4e2ce4ec2787ad0b30545e17cdedaa833b7d6b8a702038b274eaea3f4e4be9d914eeb61f1702e696c203a126854"
        );
        assert_eq!(
            hex(&sha512::hmac(b"Jefe", b"what do ya want for nothing?")),
            "164b7a7bfcf819e2e395fbe73b56e0a387bd64222e831fd610270cd7ea2505549758bf75c05a994a6d034f65f8f0e6fdcaeab1a34d4a6b4b636e070a38bce737"
        );
    }

    /// A directory whose policy is longer than any this release knows is
    /// refused by name; one with no policy to give is none.
    #[test]
    fn a_policy_of_a_newer_kind_is_refused_by_name() {
        let at = Path::new("/a/store");
        for none in [libc::ENODATA, libc::EOPNOTSUPP, libc::ENOTTY] {
            sys::no_policy(Error::from_raw_os_error(none), at).unwrap();
        }
        let e = sys::no_policy(Error::from_raw_os_error(libc::EOVERFLOW), at).unwrap_err();
        let words = e.to_string();
        assert!(
            words.contains("/a/store") && words.contains("newer"),
            "{words}"
        );
        assert_eq!(e.kind(), ErrorKind::Unsupported);
        let e = sys::no_policy(Error::from_raw_os_error(libc::EIO), at).unwrap_err();
        assert_eq!(e.raw_os_error(), Some(libc::EIO));
    }

    /// A limit or a device's error met on the way to an encrypted directory
    /// keeps its kind and its code; what says that the filesystem or the
    /// directory is not one to encrypt is a refusal.
    #[test]
    fn the_systems_own_error_is_no_refusal() {
        let at = Path::new("/a/store");
        let made = |code| sys::not_made(Error::from_raw_os_error(code), at, "not taken");
        for code in [
            libc::EDQUOT,
            libc::ENOMEM,
            libc::EACCES,
            libc::EROFS,
            libc::EIO,
        ] {
            let e = crate::Error::from(made(code));
            assert_eq!(e.raw_os_error(), Some(code), "{e}");
            assert_eq!(e.kind(), crate::ErrorKind::Io, "{e}");
            let words = e.to_string();
            assert!(
                words.contains("/a/store") && words.contains("not taken"),
                "{words}"
            );
        }
        for code in [
            libc::EOPNOTSUPP,
            libc::ENOTTY,
            libc::ENOTEMPTY,
            libc::EEXIST,
        ] {
            let e = crate::Error::from(made(code));
            assert_eq!(e.kind(), crate::ErrorKind::Unsupported, "{e}");
            assert!(e.to_string().contains("/a/store"), "{e}");
        }
    }

    /// The identifier of a key, as another implementation of HKDF derives
    /// it. That it is the kernel's own is asserted where a key is handed
    /// over (`sys::add`), which the `fscrypt` group runs.
    #[test]
    fn a_keys_identifier_is_hkdfs() {
        let key = DirKey::new(std::array::from_fn(|i| i as u8));
        assert_eq!(hex(&identifier(&key)), "37d7d76a59400083289c185526730d34");
    }
}
