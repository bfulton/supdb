//! The device's own counter, which the ordered load's device bytes are read
//! from (`env::DeviceWrites`: the block device's `stat` on Linux, the disk
//! driver's statistics on macOS), held to two writes whose answer is
//! known: one the device takes, and one it never sees. On Linux the
//! process's own count is read beside it, which agrees with the device on
//! the first and counts what it dirtied of the second.
//!
//! A binary of its own: the counter is the device's, every writer's at
//! once, and any test beside this one that writes a store would be counted
//! in it.

/// The process's `write_bytes` and `cancelled_write_bytes` from
/// `/proc/self/io`: what it dirtied, and what of that was dropped dirty.
#[cfg(target_os = "linux")]
fn process_io() -> (u64, u64) {
    let s = std::fs::read_to_string("/proc/self/io").unwrap();
    let field = |k: &str| -> u64 {
        s.lines()
            .find_map(|l| l.strip_prefix(k))
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or_else(|| panic!("/proc/self/io has no {k}"))
    };
    (field("write_bytes:"), field("cancelled_write_bytes:"))
}

/// `bytes` written to a new file at `path` a mebibyte at a time.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn write_file(path: &std::path::Path, bytes: usize) -> std::fs::File {
    use std::io::Write as _;
    let mut f = std::fs::File::create(path).unwrap();
    let piece = vec![0x5au8; 1 << 20];
    for _ in 0..bytes / piece.len() {
        f.write_all(&piece).unwrap();
    }
    f
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn the_devices_counter_takes_what_reached_the_device_and_nothing_dropped_before_it() {
    use supdb_bench::env::{sync_filesystem, DeviceWrites};
    const N: usize = 32 << 20;
    let dir = std::env::temp_dir().join(format!("supdb-devbytes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // The premise: the store's directory is on a device whose counter can
    // be read. A run whose temp directory is not would record no device
    // bytes at all, and this test would prove nothing about the one that
    // does.
    let counter = DeviceWrites::of(&dir).unwrap_or_else(|| {
        panic!(
            "{} is on no device whose write counter can be read (an overlay, a \
             tmpfs, a volume with no disk under it): the load's device bytes \
             cannot be read here",
            dir.display()
        )
    });
    let device = || counter.written_bytes().unwrap();
    let n = N as u64;

    // Written and synced: the device takes every byte. It writes the
    // file's metadata and the journal's blocks beside it, and anybody
    // else's writes in the window -- on macOS anybody's on the whole disk,
    // whose driver counts every volume on it; a quarter of the file is far
    // more than either.
    sync_filesystem(&dir).unwrap();
    let d0 = device();
    #[cfg(target_os = "linux")]
    let (w0, c0) = process_io();
    write_file(&dir.join("kept"), N).sync_all().unwrap();
    sync_filesystem(&dir).unwrap();
    let dev = device() - d0;
    eprintln!("kept: device {dev}");
    #[cfg(target_os = "linux")]
    {
        let (w1, c1) = process_io();
        let proc_ = w1 - w0;
        eprintln!("kept: process {proc_} cancelled {}", c1 - c0);
        // The file's pages, and the filesystem's metadata blocks the
        // process dirtied allocating them (bitmaps, the inode's table),
        // which it is charged for as it is for its own pages: six pages
        // of ext4's here.
        assert!(
            (n..n + n / 64).contains(&proc_),
            "the process dirtied {proc_} for {n} written"
        );
    }
    assert!(dev >= n, "the device wrote {dev} of the {n} synced");
    assert!(dev < n + n / 4, "the device wrote {dev} for {n} synced");

    #[cfg(target_os = "linux")]
    {
        // Written and dropped before any writeback: the device wrote none of
        // it -- the case the process's count gets wrong, and the one a sync
        // before the reading must not turn into a write. On Linux the process
        // counted the bytes as it dirtied them and the truncation as
        // cancelled, which is the premise that nothing was written back
        // before the removal.
        let d2 = device();
        #[cfg(target_os = "linux")]
        let (w2, c2) = process_io();
        drop(write_file(&dir.join("dropped"), N));
        std::fs::remove_file(dir.join("dropped")).unwrap();
        sync_filesystem(&dir).unwrap();
        let dev = device() - d2;
        eprintln!("dropped: device {dev}");
        #[cfg(target_os = "linux")]
        {
            let (w3, c3) = process_io();
            let (proc_, cancelled) = (w3 - w2, c3 - c2);
            eprintln!("dropped: process {proc_} cancelled {cancelled}");
            assert!(
                (n..n + n / 64).contains(&proc_),
                "the process dirtied {proc_} for {n} written"
            );
            assert_eq!(
                cancelled, n,
                "the premise: nothing of the file was written back before its removal"
            );
        }
        assert!(
            dev < n / 4,
            "the device wrote {dev} of a file it was never given"
        );
    }
    #[cfg(target_os = "macos")]
    macos_dropped(&dir, &device, n);

    std::fs::remove_dir_all(&dir).unwrap();
}

/// The bytes this process's I/O has written to disk, as macOS counts them
/// for it (`proc_pid_rusage`, `ri_diskio_byteswritten`).
#[cfg(target_os = "macos")]
fn diskio_written() -> u64 {
    // SAFETY: an all-zero struct of plain integers is a valid value.
    let mut ri: libc::rusage_info_v2 = unsafe { std::mem::zeroed() };
    // SAFETY: the buffer is the flavour's struct, as the call asks.
    let rc = unsafe {
        libc::proc_pid_rusage(
            libc::getpid(),
            libc::RUSAGE_INFO_V2,
            (&mut ri as *mut libc::rusage_info_v2).cast(),
        )
    };
    assert_eq!(
        rc,
        0,
        "proc_pid_rusage: {}",
        std::io::Error::last_os_error()
    );
    ri.ri_diskio_byteswritten
}

/// A file of `n` bytes written three ways and removed before any sync --
/// in order a mebibyte at a time, the same pieces from the last back, and
/// through a shared mapping -- with the device's count and the process's
/// read after the writes, after the file is closed, after its removal
/// and after the volume's sync. The one through the mapping is held to
/// what the device must not have written; every reading is in the
/// message, since which of the others the kernel writes back early is
/// its own.
#[cfg(target_os = "macos")]
fn macos_dropped(dir: &std::path::Path, device: &dyn Fn() -> u64, n: u64) {
    use std::io::{Seek as _, SeekFrom, Write as _};
    use std::os::unix::io::AsRawFd as _;
    let mut lines = Vec::new();
    let mut mapped_dev = u64::MAX;
    for way in ["in order", "backwards", "mapped"] {
        let path = dir.join("dropped");
        let (d0, p0) = (device(), diskio_written());
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        let piece = vec![0x5au8; 1 << 20];
        let pieces = n as usize / piece.len();
        match way {
            "in order" => {
                let mut f = &f;
                for _ in 0..pieces {
                    f.write_all(&piece).unwrap();
                }
            }
            "backwards" => {
                let mut f = &f;
                for i in (0..pieces).rev() {
                    f.seek(SeekFrom::Start((i * piece.len()) as u64)).unwrap();
                    f.write_all(&piece).unwrap();
                }
            }
            _ => {
                f.set_len(n).unwrap();
                // SAFETY: a shared mapping of the file's `n` bytes, written
                // whole and unmapped before the file is closed.
                unsafe {
                    let p = libc::mmap(
                        std::ptr::null_mut(),
                        n as usize,
                        libc::PROT_READ | libc::PROT_WRITE,
                        libc::MAP_SHARED,
                        f.as_raw_fd(),
                        0,
                    );
                    assert_ne!(
                        p,
                        libc::MAP_FAILED,
                        "mmap: {}",
                        std::io::Error::last_os_error()
                    );
                    std::ptr::write_bytes(p.cast::<u8>(), 0x5a, n as usize);
                    libc::munmap(p, n as usize);
                }
            }
        }
        let written = (device() - d0, diskio_written() - p0);
        drop(f);
        let closed = (device() - d0, diskio_written() - p0);
        std::fs::remove_file(&path).unwrap();
        let removed = (device() - d0, diskio_written() - p0);
        supdb_bench::env::sync_filesystem(dir).unwrap();
        let synced = (device() - d0, diskio_written() - p0);
        let line = format!(
            "dropped {way}: (device, process) written {written:?} closed {closed:?} \
             removed {removed:?} synced {synced:?}"
        );
        eprintln!("{line}");
        lines.push(line);
        if way == "mapped" {
            mapped_dev = synced.0;
        }
    }
    assert!(
        mapped_dev < n / 4,
        "the device wrote {mapped_dev} of a file it was never given: {lines:#?}"
    );
}

/// Elsewhere the counter is not read, and the load records no device
/// bytes rather than another quantity under their name.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[test]
fn elsewhere_no_device_is_read() {
    let dir = std::env::temp_dir();
    assert!(supdb_bench::env::DeviceWrites::of(&dir).is_none());
}
