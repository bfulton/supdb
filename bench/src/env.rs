//! The host, as read. Feeds `MachineInfo`; nothing here classifies.

use crate::machine::Machine;
use crate::row::MachineInfo;

// `level_missing`: written by `build.rs` from its `LEVELS` for the target.
include!(concat!(env!("OUT_DIR"), "/level.rs"));

fn read(p: &str) -> Option<String> {
    std::fs::read_to_string(p).ok()
}

fn trimmed(p: &str) -> Option<String> {
    read(p)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Everything a row records about the machine.
pub fn capture() -> MachineInfo {
    let m = Machine::detect();
    let (cpu_model, cpus, mem_total_kb) = cpu_and_memory();
    // The device the stores are built on: the temp directory's, which is
    // where `run` puts every store.
    let dev = block_device_of(&std::env::temp_dir());
    MachineInfo {
        arch: std::env::consts::ARCH.to_string(),
        cpu_model,
        cpus,
        mem_total_kb,
        page_size: m.page_size as u64,
        cache_line: m.cache_line,
        cache_line_detected: m.cache_line_detected,
        l1d: m.l1d,
        l2: m.l2,
        l3: m.l3,
        kernel: kernel(),
        governor: trimmed("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor")
            .unwrap_or_else(|| "unknown".into()),
        thp: trimmed("/sys/kernel/mm/transparent_hugepage/enabled")
            .unwrap_or_else(|| "unknown".into()),
        smt_on: trimmed("/sys/devices/system/cpu/smt/active").as_deref() == Some("1"),
        pmu_available: read("/proc/sys/kernel/perf_event_paranoid").is_some()
            && std::path::Path::new("/sys/bus/event_source/devices/cpu").exists(),
        aslr_disabled: trimmed("/proc/sys/kernel/randomize_va_space").as_deref() == Some("0"),
        virtualised: virtualised(),
        mem_limit_bytes: None,
        read_ahead_kb: dev.as_deref().and_then(|d| queue_num(d, "read_ahead_kb")),
        rotational: dev
            .as_deref()
            .and_then(|d| queue_num(d, "rotational"))
            .map(|n| n != 0),
        write_cache: dev
            .as_deref()
            .and_then(|d| trimmed(&format!("/sys/block/{d}/queue/write_cache"))),
        device: dev,
        filesystem: filesystem_of(&std::env::temp_dir()),
    }
}

/// What stores in memory are on: a filesystem that keeps its files there,
/// or a block device that does, each by name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RamBacked {
    Filesystem(&'static str),
    Device(String),
}

impl RamBacked {
    /// The thing itself, for a line that names it.
    pub fn what(&self) -> String {
        match self {
            RamBacked::Filesystem(name) => format!("{name}, a filesystem in memory"),
            RamBacked::Device(name) => format!("{name}, a RAM-backed block device"),
        }
    }
}

/// What is in memory under `path`, or none. First the filesystem: a tmpfs
/// or a ramfs has no block device to ask, and a sync on it waits for
/// nothing. Then the device: zram, a
/// loop device, brd, anything the kernel files under
/// `/sys/devices/virtual/block/`, where a disk's entry names its bus,
/// that is not a mapping over a disk (`virtual_block_device`).
/// Such a device answers a fault in microseconds where the machine's
/// disk takes tens, with the kernel's reclaim and the engine's page
/// touches the same, so a pairing on one reads the disk's counts at a
/// price no user pays: `scripts/zram.sh` runs `ab` on one for the
/// counts, `run` refuses both, and `ab` names it on its table. One
/// definition for every platform: off Linux neither is found, so nothing
/// is RAM-backed there, and the helper below is used on every target
/// rather than dead code on all but one.
pub fn ram_backed(path: &std::path::Path) -> Option<RamBacked> {
    if let Some(fs) = memory_filesystem(path) {
        return Some(RamBacked::Filesystem(fs));
    }
    let dev = block_device_of(path)?;
    virtual_block_device(std::path::Path::new("/sys/block"), &dev).then_some(RamBacked::Device(dev))
}

/// The filesystem that keeps `path` in memory, by name, or none: by the
/// magic number `statfs` answers (`include/uapi/linux/magic.h`).
#[cfg(target_os = "linux")]
fn memory_filesystem(path: &std::path::Path) -> Option<&'static str> {
    use std::os::unix::ffi::OsStrExt as _;
    const TMPFS_MAGIC: u32 = 0x0102_1994;
    const RAMFS_MAGIC: u32 = 0x8584_58f6;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: an all-zero `statfs` is a valid value of the type.
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: a NUL-terminated path and a buffer of the type.
    if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    // The magic is 32 bits, in a field whose width and sign are the
    // target's.
    match st.f_type as u32 {
        TMPFS_MAGIC => Some("tmpfs"),
        RAMFS_MAGIC => Some("ramfs"),
        _ => None,
    }
}

#[cfg(not(target_os = "linux"))]
fn memory_filesystem(_path: &std::path::Path) -> Option<&'static str> {
    None
}

/// The filesystem holding `path` and the options it is mounted with, as
/// the kernel lists them (`ext4 rw,relatime,discard`), or none where the
/// listing names none.
#[cfg(target_os = "linux")]
fn filesystem_of(path: &std::path::Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let path = std::fs::canonicalize(path).ok()?;
    let dev = std::fs::metadata(&path).ok()?.dev();
    let number = format!("{}:{}", libc::major(dev), libc::minor(dev));
    mounted(&read("/proc/self/mountinfo")?, &path, &number)
}

/// Off Linux the type alone, by `statfs`'s name for it.
#[cfg(target_os = "macos")]
fn filesystem_of(path: &std::path::Path) -> Option<String> {
    use std::os::unix::ffi::OsStrExt as _;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: an all-zero `statfs` is a valid value of the type.
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: a NUL-terminated path and a buffer of the type.
    if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    // SAFETY: the kernel NUL-terminates the name within the array.
    let name = unsafe { std::ffi::CStr::from_ptr(st.f_fstypename.as_ptr()) };
    Some(name.to_str().ok()?.to_string())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn filesystem_of(_path: &std::path::Path) -> Option<String> {
    None
}

/// The mount of `mountinfo` (`Documentation/filesystems/proc.rst`, 3.5)
/// that holds `path`: of the mounts whose point `path` is under, the
/// deepest, and of one point's the last, which covers the ones before it.
/// Its type, then its options and the superblock's, each said once. One of
/// the device `number` (`254:0`) is taken over any other, since a mount
/// made in another namespace may list a point `path` does not reach.
#[cfg(target_os = "linux")]
fn mounted(mountinfo: &str, path: &std::path::Path, number: &str) -> Option<String> {
    let mut best: Option<((bool, usize), String)> = None;
    for line in mountinfo.lines() {
        let Some((head, tail)) = line.split_once(" - ") else {
            continue;
        };
        let head: Vec<&str> = head.split(' ').collect();
        let tail: Vec<&str> = tail.split(' ').collect();
        let (Some(dev), Some(point), Some(options)) = (head.get(2), head.get(4), head.get(5))
        else {
            continue;
        };
        // A space in a mount point is written as its octal escape.
        let point = point.replace("\\040", " ");
        if !path.starts_with(&point) {
            continue;
        }
        let depth = std::path::Path::new(&point).components().count();
        let rank = (*dev == number, depth);
        if best.as_ref().is_some_and(|(b, _)| *b > rank) {
            continue;
        }
        let mut said: Vec<&str> = Vec::new();
        for o in options
            .split(',')
            .chain(tail.get(2).unwrap_or(&"").split(','))
        {
            if !o.is_empty() && !said.contains(&o) {
                said.push(o);
            }
        }
        best = Some((rank, format!("{} {}", tail[0], said.join(","))));
    }
    best.map(|(_, fs)| fs)
}

/// Whether `sys_block/<dev>` is a device with no disk under it: one the
/// kernel files under its virtual devices that maps no other device, or
/// maps one that is such a device itself.
///
/// The kernel files a device-mapper volume and an md array as virtual
/// too, and those are the devices under them, which their `slaves`
/// directory names. The first version asked for the virtual link alone,
/// and a hosted runner whose work disk was a device-mapper volume
/// (`dm-0`) was refused as RAM-backed: the test that runs a pass in a
/// process of its own failed on it with the engine and the suite
/// unchanged, where the same job on the runner beside it passed.
fn virtual_block_device(sys_block: &std::path::Path, dev: &str) -> bool {
    no_disk_under(&sys_block.join(dev), 0)
}

/// `virtual_block_device` for a device by its link: under `/sys/block`,
/// or in the `slaves` of the device mapped over it. A stack of mappings
/// is a few deep; past eight it is taken for what its link says.
fn no_disk_under(link: &std::path::Path, depth: usize) -> bool {
    // Where the link leads, through every link on the way: a slave's
    // link to a device beside it is `../../zram0`, which names no
    // directory it passes.
    let filed_virtual = std::fs::canonicalize(link)
        .or_else(|_| std::fs::read_link(link))
        .map(|target| target.components().any(|c| c.as_os_str() == "virtual"))
        .unwrap_or(false);
    if !filed_virtual {
        return false;
    }
    let under: Vec<std::path::PathBuf> = std::fs::read_dir(link.join("slaves"))
        .map(|d| d.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    if under.is_empty() || depth >= 8 {
        return true;
    }
    under.iter().any(|s| no_disk_under(s, depth + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An x86 host is told by its processor's flag where nothing names the
    /// hypervisor. An ARM one has no such flag, and is told by its vendor or
    /// its device tree, or not at all, which is not bare metal.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn a_guest_is_told_on_arm_as_on_x86() {
        let of = |product: &str, vendor: &str, kind: &str, cpuinfo: &str, tree: &str, x86| {
            let some = |s: &str| (!s.is_empty()).then(|| s.to_string());
            hypervisor(&Signs {
                product: some(product),
                vendor: some(vendor),
                kind: some(kind),
                cpuinfo: cpuinfo.into(),
                tree: some(tree),
                x86,
            })
        };
        let flags = "processor : 0\nflags : fpu hypervisor sse2\n";
        assert_eq!(of("", "", "", flags, "", true), "hypervisor");
        assert_eq!(
            of("PowerEdge", "Dell Inc.", "", "flags : fpu\n", "", true),
            "none"
        );
        assert_eq!(
            of("Virtual Machine", "Microsoft", "", "", "", false),
            "hyper-v"
        );
        assert_eq!(of("", "", "xen", "", "", false), "xen");
        assert_eq!(of("", "", "zvm", "", "", false), "hypervisor");
        assert_eq!(of("m7g.xlarge", "Amazon EC2", "", "", "", false), "ec2");
        assert_eq!(of("m7g.metal", "Amazon EC2", "", "", "", false), "none");
        assert_eq!(of("", "", "", "", "linux,kvm", false), "kvm");
        assert_eq!(of("", "", "", "", "acme,vmm", false), "hypervisor");
        assert_eq!(of("Altra", "Ampere", "", "", "", false), "none");
        assert_eq!(of("", "", "", "processor : 0\n", "", false), "unknown");
    }

    /// A device under the kernel's virtual devices is RAM-backed by this
    /// test, a disk under its bus is not, and a name with no entry is not.
    #[test]
    fn a_virtual_block_device_is_told_from_a_disk_by_its_link() {
        let root =
            std::env::temp_dir().join(format!("supdb-bench-sysblock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::os::unix::fs::symlink("../devices/virtual/block/zram0", root.join("zram0")).unwrap();
        std::os::unix::fs::symlink("../devices/virtual/block/loop3", root.join("loop3")).unwrap();
        std::os::unix::fs::symlink(
            "../devices/pci0000:00/0000:00:02.0/virtio1/block/vda",
            root.join("vda"),
        )
        .unwrap();
        assert!(virtual_block_device(&root, "zram0"));
        assert!(virtual_block_device(&root, "loop3"));
        assert!(!virtual_block_device(&root, "vda"));
        assert!(!virtual_block_device(&root, "nvme0n1"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A tmpfs has no block device to be virtual, and its files are in
    /// memory all the same: it is found by its own number, under a path
    /// that is one, and a directory on a disk is not one.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_filesystem_in_memory_is_ram_backed_with_no_device_under_it() {
        let shm = std::path::Path::new("/dev/shm");
        assert_eq!(block_device_of(shm), None, "the premise: no device");
        assert_eq!(ram_backed(shm), Some(RamBacked::Filesystem("tmpfs")));
        assert_eq!(
            ram_backed(shm).unwrap().what(),
            "tmpfs, a filesystem in memory"
        );
        assert_eq!(memory_filesystem(std::path::Path::new("/proc")), None);
        assert_eq!(memory_filesystem(std::path::Path::new("/no/such")), None);
    }

    /// The filesystem a row names is the deepest mount over the stores, by
    /// the device their directory is on, its options and its superblock's
    /// each once.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_rows_filesystem_is_the_mount_its_stores_are_on() {
        let info = "\
28 1 254:0 / / rw,relatime shared:1 - ext4 /dev/vda rw,discard,errors=remount-ro\n\
26 24 0:24 / /dev/shm rw,relatime - tmpfs tmpfs rw,size=16473164k\n\
40 28 254:16 / /mnt/a\\040b rw,noatime - xfs /dev/vdb rw,attr2\n\
41 28 254:32 / /mnt rw - btrfs /dev/vdc rw,ssd\n\
42 28 254:48 / /mnt rw,nodev - f2fs /dev/vdd rw\n";
        let at = |p: &str, dev: &str| mounted(info, std::path::Path::new(p), dev);
        assert_eq!(
            at("/tmp/x", "254:0").as_deref(),
            Some("ext4 rw,relatime,discard,errors=remount-ro")
        );
        assert_eq!(
            at("/mnt/a b/x", "254:16").as_deref(),
            Some("xfs rw,noatime,attr2")
        );
        // A number no mount is listed under, as a btrfs subvolume's is not:
        // the deepest, whatever is listed after it.
        assert_eq!(
            at("/mnt/a b/x", "0:99").as_deref(),
            Some("xfs rw,noatime,attr2")
        );
        // Two mounts of one point: the later covers the earlier.
        assert_eq!(at("/mnt/x", "254:48").as_deref(), Some("f2fs rw,nodev"));
        // A point listed that the path does not reach: the device says so.
        assert_eq!(at("/mnt/x", "254:32").as_deref(), Some("btrfs rw,ssd"));
        assert_eq!(
            at("/dev/shm", "0:24").as_deref(),
            Some("tmpfs rw,relatime,size=16473164k")
        );
        // And of this host, a row carries one.
        let fs = capture().filesystem.expect("the temp directory is mounted");
        assert!(fs.contains(" rw"), "{fs}");
    }

    /// A mapped volume is what it maps. The tree is sysfs's shape: the
    /// devices' directories, each mapped one's `slaves` linking to the
    /// devices under it, and `block/` linking to every whole device. A
    /// volume over a disk's partition is a disk's, one over zram is not,
    /// one stacked over another follows it down, and one over a disk and
    /// zram both is refused with the zram under it.
    #[test]
    fn a_mapped_volume_is_ram_backed_only_where_what_it_maps_is() {
        use std::os::unix::fs::symlink;
        let root = std::env::temp_dir().join(format!("supdb-bench-sysdm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let block = root.join("block");
        let virt = root.join("devices/virtual/block");
        let disk = root.join("devices/pci0000:00/0000:00:02.0/virtio1/block/vda");
        std::fs::create_dir_all(&block).unwrap();
        std::fs::create_dir_all(disk.join("vda2")).unwrap();
        symlink(
            "../devices/pci0000:00/0000:00:02.0/virtio1/block/vda",
            block.join("vda"),
        )
        .unwrap();
        for dev in ["zram0", "dm-0", "dm-1", "dm-2", "dm-3"] {
            std::fs::create_dir_all(virt.join(dev).join("slaves")).unwrap();
            symlink(format!("../devices/virtual/block/{dev}"), block.join(dev)).unwrap();
        }
        // A slave's link as sysfs writes it, relative to the `slaves`
        // directory it is in.
        let partition = "../../../../pci0000:00/0000:00:02.0/virtio1/block/vda/vda2";
        symlink(partition, virt.join("dm-0/slaves/vda2")).unwrap();
        symlink("../../zram0", virt.join("dm-1/slaves/zram0")).unwrap();
        symlink("../../dm-0", virt.join("dm-2/slaves/dm-0")).unwrap();
        symlink(partition, virt.join("dm-3/slaves/vda2")).unwrap();
        symlink("../../zram0", virt.join("dm-3/slaves/zram0")).unwrap();
        assert!(!virtual_block_device(&block, "vda"));
        assert!(virtual_block_device(&block, "zram0"));
        assert!(
            !virtual_block_device(&block, "dm-0"),
            "a volume over a disk"
        );
        assert!(virtual_block_device(&block, "dm-1"), "a volume over zram");
        assert!(
            !virtual_block_device(&block, "dm-2"),
            "a volume over a volume"
        );
        assert!(virtual_block_device(&block, "dm-3"), "a volume over both");
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// A number from the device's queue directory, or none where the file is
/// not there or does not parse.
fn queue_num(dev: &str, name: &str) -> Option<u64> {
    trimmed(&format!("/sys/block/{dev}/queue/{name}")).and_then(|s| s.parse().ok())
}

/// The block device holding `path`, by name under `/sys/block` (`vda`):
/// the device number the file sits on, resolved through `/sys/dev/block`,
/// and a partition resolved to its disk, since the queue and the stat are
/// the disk's. None where the device has no entry there -- an overlay or
/// a tmpfs, whose numbers are anonymous -- or on a host without `/sys`.
#[cfg(target_os = "linux")]
pub fn block_device_of(path: &std::path::Path) -> Option<String> {
    let link = std::fs::read_link(dev_block_entry(path)?).ok()?;
    let sys = std::path::Path::new("/sys/dev/block").join(&link);
    let node = if sys.join("partition").exists() {
        sys.parent()?.to_path_buf()
    } else {
        sys
    };
    let name = node.file_name()?.to_str()?.to_string();
    std::path::Path::new("/sys/block")
        .join(&name)
        .exists()
        .then_some(name)
}

#[cfg(not(target_os = "linux"))]
pub fn block_device_of(_path: &std::path::Path) -> Option<String> {
    None
}

/// `/sys/dev/block/MAJ:MIN` for the device number the file at `path`
/// sits on, whether or not the kernel has an entry there.
#[cfg(target_os = "linux")]
fn dev_block_entry(path: &std::path::Path) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let dev = std::fs::metadata(path).ok()?.dev();
    // The kernel's encoding of a device number (`include/linux/kdev_t.h`,
    // the `new_encode_dev` form glibc's `major` and `minor` undo): twelve
    // bits of major split around the low byte of minor.
    let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff);
    let minor = (dev & 0xff) | ((dev >> 12) & !0xff);
    Some(std::path::PathBuf::from(format!(
        "/sys/dev/block/{major}:{minor}"
    )))
}

/// The `stat` file of the block device the filesystem holding `path` is
/// on, as the kernel counts that device's requests: the partition where
/// the filesystem is on one, the disk where it is on the disk, the
/// mapped volume where it is on one. Not the disk under a partition, whose
/// counts are every partition's. None where the device number has no
/// block device behind it -- an overlay, a tmpfs, whose numbers are
/// anonymous -- and off Linux.
#[cfg(target_os = "linux")]
pub fn device_stat_of(path: &std::path::Path) -> Option<std::path::PathBuf> {
    let stat = dev_block_entry(path)?.join("stat");
    device_written_bytes(&stat).map(|_| stat)
}

#[cfg(not(target_os = "linux"))]
pub fn device_stat_of(_path: &std::path::Path) -> Option<std::path::PathBuf> {
    None
}

/// The bytes a block device has written since it appeared, from its
/// `stat` file: the seventh field, sectors written, which the kernel
/// counts in 512-byte units whatever the device's own sector size
/// (`Documentation/block/stat.rst`), as each write request completes.
/// What the device was asked to write, by whichever process or kernel
/// thread asked, a filesystem's journal and metadata included.
pub fn device_written_bytes(stat: &std::path::Path) -> Option<u64> {
    let text = std::fs::read_to_string(stat).ok()?;
    stat_written_bytes(&text)
}

/// `device_written_bytes` of a `stat` file's text.
fn stat_written_bytes(text: &str) -> Option<u64> {
    let sectors: u64 = text.split_whitespace().nth(6)?.parse().ok()?;
    sectors.checked_mul(512)
}

/// The counter the load's device bytes are read from: what the disk under
/// a directory has written, as the disk's own driver counts it. On Linux
/// the `stat` of the block device the filesystem is on
/// (`device_stat_of`); on macOS the statistics IOKit's block storage
/// driver keeps for the disk under the volume, which are the whole
/// disk's, every volume and partition on it together. None where no such
/// device is under the directory, and on any other host.
pub struct DeviceWrites {
    #[cfg(target_os = "linux")]
    stat: std::path::PathBuf,
    #[cfg(target_os = "macos")]
    driver: iokit::Driver,
}

impl DeviceWrites {
    #[cfg(target_os = "linux")]
    pub fn of(path: &std::path::Path) -> Option<DeviceWrites> {
        device_stat_of(path).map(|stat| DeviceWrites { stat })
    }

    #[cfg(target_os = "macos")]
    pub fn of(path: &std::path::Path) -> Option<DeviceWrites> {
        let driver = iokit::Driver::under(path)?;
        driver.written_bytes()?;
        Some(DeviceWrites { driver })
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    pub fn of(_path: &std::path::Path) -> Option<DeviceWrites> {
        None
    }

    /// The bytes the device has written since it appeared, or none where
    /// the counter cannot be read.
    pub fn written_bytes(&self) -> Option<u64> {
        #[cfg(target_os = "linux")]
        return device_written_bytes(&self.stat);
        #[cfg(target_os = "macos")]
        return self.driver.written_bytes();
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        None
    }
}

/// The disk's write counter on macOS, through IOKit and CoreFoundation by
/// their C interfaces: the volume's BSD name from `statfs`, its registry
/// entry by that name, and up the service plane to the
/// `IOBlockStorageDriver` the disk's media hang from, whose `Statistics`
/// dictionary counts the bytes it has written (`Bytes (Write)`,
/// `kIOBlockStorageDriverStatisticsBytesWrittenKey` in IOKit's headers).
/// An APFS volume is media of its container, which is media of a
/// partition of the disk, so the walk passes through each of them.
#[cfg(target_os = "macos")]
mod iokit {
    use std::ffi::{c_char, c_int, c_void, CStr, CString};

    /// `io_object_t`, a Mach port name.
    type IoObject = u32;
    type CfRef = *const c_void;

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOBSDNameMatching(main_port: u32, options: u32, name: *const c_char) -> *mut c_void;
        fn IOServiceGetMatchingService(main_port: u32, matching: *mut c_void) -> IoObject;
        fn IOObjectConformsTo(object: IoObject, class: *const c_char) -> c_int;
        fn IORegistryEntryGetParentEntry(
            entry: IoObject,
            plane: *const c_char,
            parent: *mut IoObject,
        ) -> c_int;
        fn IORegistryEntryCreateCFProperty(
            entry: IoObject,
            key: CfRef,
            allocator: CfRef,
            options: u32,
        ) -> CfRef;
        fn IOObjectRelease(object: IoObject) -> c_int;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringCreateWithCString(alloc: CfRef, s: *const c_char, encoding: u32) -> CfRef;
        fn CFDictionaryGetValue(dict: CfRef, key: CfRef) -> CfRef;
        fn CFNumberGetValue(number: CfRef, kind: isize, value: *mut c_void) -> u8;
        fn CFGetTypeID(cf: CfRef) -> usize;
        fn CFDictionaryGetTypeID() -> usize;
        fn CFNumberGetTypeID() -> usize;
        fn CFRelease(cf: CfRef);
    }

    /// `kIOMainPortDefault`, the null port, which IOKit takes for its own.
    const MAIN_PORT: u32 = 0;
    const UTF8: u32 = 0x0800_0100;
    /// `kCFNumberSInt64Type`.
    const SINT64: isize = 4;

    /// A CoreFoundation object this module made, released when dropped.
    struct Cf(CfRef);

    impl Cf {
        fn string(s: &CStr) -> Option<Cf> {
            // SAFETY: a NUL-terminated string and the default allocator.
            let r = unsafe { CFStringCreateWithCString(std::ptr::null(), s.as_ptr(), UTF8) };
            (!r.is_null()).then_some(Cf(r))
        }
    }

    impl Drop for Cf {
        fn drop(&mut self) {
            // SAFETY: an object made by a create call, released once.
            unsafe { CFRelease(self.0) }
        }
    }

    /// A registry entry this module holds a reference to.
    pub struct Driver(IoObject);

    impl Drop for Driver {
        fn drop(&mut self) {
            if self.0 != 0 {
                // SAFETY: a reference IOKit handed out, released once.
                unsafe { IOObjectRelease(self.0) };
            }
        }
    }

    impl Driver {
        /// The block storage driver of the disk the volume holding `path`
        /// is on, or none: a volume whose source is no disk (devfs, an
        /// automount map, a network share), or a disk with no such driver
        /// above it.
        pub fn under(path: &std::path::Path) -> Option<Driver> {
            use std::os::unix::ffi::OsStrExt as _;
            let c = CString::new(path.as_os_str().as_bytes()).ok()?;
            // SAFETY: an all-zero `statfs` is a valid value of the type.
            let mut st: libc::statfs = unsafe { std::mem::zeroed() };
            // SAFETY: a NUL-terminated path and a buffer of the type.
            if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
                return None;
            }
            // SAFETY: the kernel NUL-terminates the name within the array.
            let from = unsafe { CStr::from_ptr(st.f_mntfromname.as_ptr()) };
            let name = from.to_bytes().strip_prefix(b"/dev/")?;
            if !name.starts_with(b"disk") {
                return None;
            }
            let name = CString::new(name).ok()?;
            // SAFETY: a NUL-terminated name; the dictionary returned is
            // consumed by the call it is handed to.
            let matching = unsafe { IOBSDNameMatching(MAIN_PORT, 0, name.as_ptr()) };
            if matching.is_null() {
                return None;
            }
            // SAFETY: as above.
            let mut entry = Driver(unsafe { IOServiceGetMatchingService(MAIN_PORT, matching) });
            while entry.0 != 0 {
                // SAFETY: an entry held, and a NUL-terminated class name.
                if unsafe { IOObjectConformsTo(entry.0, c"IOBlockStorageDriver".as_ptr()) } != 0 {
                    return Some(entry);
                }
                let mut parent: IoObject = 0;
                // SAFETY: an entry held, the plane's name, and the parent's
                // slot; the parent comes back with a reference of its own.
                let kr = unsafe {
                    IORegistryEntryGetParentEntry(entry.0, c"IOService".as_ptr(), &mut parent)
                };
                entry = Driver(if kr == 0 { parent } else { 0 });
            }
            None
        }

        /// The bytes the driver has written, from its `Statistics`.
        pub fn written_bytes(&self) -> Option<u64> {
            let key = Cf::string(c"Statistics")?;
            // SAFETY: an entry held and a key made above; the property is
            // a new reference, released by its `Cf`.
            let stats =
                unsafe { IORegistryEntryCreateCFProperty(self.0, key.0, std::ptr::null(), 0) };
            if stats.is_null() {
                return None;
            }
            let stats = Cf(stats);
            // SAFETY: an object held, asked its type.
            if unsafe { CFGetTypeID(stats.0) != CFDictionaryGetTypeID() } {
                return None;
            }
            let field = Cf::string(c"Bytes (Write)")?;
            // SAFETY: a dictionary held; the value is borrowed from it.
            let n = unsafe { CFDictionaryGetValue(stats.0, field.0) };
            // SAFETY: as above, the value asked its type while the
            // dictionary is held.
            if n.is_null() || unsafe { CFGetTypeID(n) != CFNumberGetTypeID() } {
                return None;
            }
            let mut v: i64 = 0;
            // SAFETY: a number held through its dictionary, read into an
            // `i64` as `kCFNumberSInt64Type` says.
            let ok = unsafe { CFNumberGetValue(n, SINT64, (&mut v as *mut i64).cast()) };
            (ok != 0).then(|| u64::try_from(v).ok()).flatten()
        }
    }
}

/// Every write the filesystem holding `dir` has been handed, data and
/// metadata, made durable, so that a reading of the device's counter
/// after it covers them: `syncfs(2)` on Linux, the volume's sync on macOS
/// (`fsync_volume_np`, waiting, and through the disk's cache), nothing
/// elsewhere, where the counter is not read either. The result is the
/// sync's own.
#[cfg(target_os = "linux")]
pub fn sync_filesystem(dir: &std::path::Path) -> Result<(), String> {
    use std::os::unix::io::AsRawFd as _;
    let f = std::fs::File::open(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    // SAFETY: a syscall on a descriptor this function holds open.
    if unsafe { libc::syncfs(f.as_raw_fd()) } != 0 {
        return Err(format!(
            "syncfs {}: {}",
            dir.display(),
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub fn sync_filesystem(dir: &std::path::Path) -> Result<(), String> {
    use std::os::unix::io::AsRawFd as _;
    unsafe extern "C" {
        /// `<unistd.h>`: the volume holding the descriptor synced, as its
        /// flags say; 0, or the error.
        fn fsync_volume_np(fd: std::ffi::c_int, flags: std::ffi::c_int) -> std::ffi::c_int;
    }
    /// `SYNC_VOLUME_FULLSYNC | SYNC_VOLUME_WAIT`.
    const FULL_AND_WAIT: std::ffi::c_int = 0x01 | 0x02;
    let f = std::fs::File::open(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    // SAFETY: a call on a descriptor this function holds open.
    let rc = unsafe { fsync_volume_np(f.as_raw_fd(), FULL_AND_WAIT) };
    if rc != 0 {
        let e = if rc == -1 {
            std::io::Error::last_os_error()
        } else {
            std::io::Error::from_raw_os_error(rc)
        };
        return Err(format!("fsync_volume_np {}: {e}", dir.display()));
    }
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn sync_filesystem(_dir: &std::path::Path) -> Result<(), String> {
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn cpu_and_memory() -> (String, usize, u64) {
    let cpuinfo = read("/proc/cpuinfo").unwrap_or_default();
    let model = cpuinfo
        .lines()
        .find(|l| l.starts_with("model name"))
        .and_then(|l| l.split(':').nth(1))
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| "unknown".into());
    let cpus = cpuinfo
        .lines()
        .filter(|l| l.starts_with("processor"))
        .count()
        .max(1);
    let mem = read("/proc/meminfo")
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("MemTotal"))
                .and_then(|l| l.split_whitespace().nth(1).map(|v| v.to_string()))
        })
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    (model, cpus, mem)
}

#[cfg(target_os = "macos")]
fn cpu_and_memory() -> (String, usize, u64) {
    use crate::machine::{sysctl_num, sysctl_str};
    (
        sysctl_str("machdep.cpu.brand_string").unwrap_or_else(|| "unknown".into()),
        sysctl_num("hw.ncpu").unwrap_or(1),
        (sysctl_num("hw.memsize").unwrap_or(0) / 1024) as u64,
    )
}

/// The machine's memory in bytes, or an error where the host does not say.
pub fn memory_bytes() -> Result<u64, String> {
    match cpu_and_memory().2 {
        0 => Err("this host does not say its memory".to_string()),
        kib => Ok(kib * 1024),
    }
}

#[cfg(not(target_os = "macos"))]
fn kernel() -> String {
    trimmed("/proc/sys/kernel/osrelease").unwrap_or_default()
}

#[cfg(target_os = "macos")]
fn kernel() -> String {
    crate::machine::sysctl_str("kern.osrelease").unwrap_or_default()
}

/// `none` on bare metal, the hypervisor's name where the host gives one,
/// `hypervisor` where it only says there is one, and `unknown` where
/// nothing says either way.
#[cfg(not(target_os = "macos"))]
fn virtualised() -> String {
    let dmi = |f: &str| trimmed(&format!("/sys/class/dmi/id/{f}"));
    hypervisor(&Signs {
        product: dmi("product_name"),
        vendor: dmi("sys_vendor"),
        kind: trimmed("/sys/hypervisor/type"),
        cpuinfo: read("/proc/cpuinfo").unwrap_or_default(),
        tree: trimmed("/proc/device-tree/hypervisor/compatible"),
        x86: cfg!(any(target_arch = "x86_64", target_arch = "x86")),
    })
    .into()
}

/// What a Linux host says of the machine it runs on.
#[cfg(not(target_os = "macos"))]
struct Signs {
    /// DMI's product and vendor, which most clouds and VMMs name themselves
    /// in.
    product: Option<String>,
    vendor: Option<String>,
    /// What the kernel says it is a guest of.
    kind: Option<String>,
    cpuinfo: String,
    /// The device tree's node of a hypervisor, which an ARM guest may have in
    /// place of DMI.
    tree: Option<String>,
    x86: bool,
}

/// The hypervisor by a host's signs. An x86 processor says itself whether it
/// is a guest's, by the `hypervisor` flag, so its absence is bare metal. An
/// ARM one has no such flag: a guest there is told by its DMI or its device
/// tree, and where neither names a hypervisor and no DMI names a machine at
/// all, nothing was told.
#[cfg(not(target_os = "macos"))]
fn hypervisor(on: &Signs) -> &'static str {
    let named = |s: &Option<String>, of: &[(&str, &'static str)]| {
        let l = s.as_ref()?.to_ascii_lowercase();
        Some(of.iter().find(|(needle, _)| l.contains(needle))?.1)
    };
    const PRODUCTS: [(&str, &str); 10] = [
        ("firecracker", "firecracker"),
        ("kvm", "kvm"),
        ("qemu", "qemu"),
        ("vmware", "vmware"),
        ("virtualbox", "virtualbox"),
        ("hyper-v", "hyper-v"),
        ("virtual machine", "hyper-v"),
        ("xen", "xen"),
        ("google compute engine", "gce"),
        ("amazon ec2", "ec2"),
    ];
    if let Some(h) = named(&on.product, &PRODUCTS).or_else(|| named(&on.kind, &PRODUCTS)) {
        return h;
    }
    if on.kind.is_some() {
        return "hypervisor";
    }
    if on.x86 {
        let flag =
            |l: &str| l.starts_with("flags") && l.split_whitespace().any(|f| f == "hypervisor");
        return if on.cpuinfo.lines().any(flag) {
            "hypervisor"
        } else {
            "none"
        };
    }
    if let Some(h) = named(&on.tree, &PRODUCTS) {
        return h;
    }
    if on.tree.is_some() {
        return "hypervisor";
    }
    // EC2 names the size of the instance in the product, and its bare
    // metal sizes end in `metal`.
    if let Some(h) = named(&on.vendor, &PRODUCTS) {
        let metal = |p: &String| p.contains("metal");
        return match h {
            "ec2" if on.product.as_ref().is_some_and(metal) => "none",
            h => h,
        };
    }
    if on.product.is_some() || on.vendor.is_some() {
        "none"
    } else {
        "unknown"
    }
}

#[cfg(target_os = "macos")]
fn virtualised() -> String {
    match crate::machine::sysctl_num("kern.hv_vmm_present") {
        Some(1) => "hypervisor".into(),
        _ => "none".into(),
    }
}

/// Bytes this process has moved to and from the device, cumulative.
///
/// `load` reports device bytes written per byte stored from the delta
/// across the load: a different quantity from file size, and the one that
/// says what a durable commit actually costs the device.
#[derive(Clone, Copy, Debug, Default)]
pub struct IoCounters {
    pub write_bytes: u64,
    pub read_bytes: u64,
    /// Bytes the process handed the kernel through its write calls
    /// (`wchar`): what it asked written, whether or not the device ever
    /// wrote it, and nothing written through a mapping or by asynchronous
    /// I/O. None where the platform keeps no such count (macOS, or a
    /// Linux with no `/proc/self/io`): a zero there was a count of
    /// nothing, and a row carried it beside the device's bytes as a load
    /// that handed the kernel none.
    pub handed_bytes: Option<u64>,
}

impl IoCounters {
    #[cfg(not(target_os = "macos"))]
    pub fn read_now() -> IoCounters {
        let mut c = IoCounters::default();
        if let Some(s) = read("/proc/self/io") {
            for line in s.lines() {
                let mut it = line.split(':');
                let (Some(k), Some(v)) = (it.next(), it.next()) else {
                    continue;
                };
                let v: u64 = v.trim().parse().unwrap_or(0);
                match k {
                    "write_bytes" => c.write_bytes = v,
                    "read_bytes" => c.read_bytes = v,
                    "wchar" => c.handed_bytes = Some(v),
                    _ => {}
                }
            }
        }
        c
    }

    #[cfg(target_os = "macos")]
    pub fn read_now() -> IoCounters {
        let mut ru: libc::rusage_info_v2 = unsafe { std::mem::zeroed() };
        let rc = unsafe {
            libc::proc_pid_rusage(
                std::process::id() as libc::c_int,
                libc::RUSAGE_INFO_V2,
                &mut ru as *mut libc::rusage_info_v2 as *mut libc::rusage_info_t,
            )
        };
        if rc == 0 {
            IoCounters {
                write_bytes: ru.ri_diskio_byteswritten,
                read_bytes: ru.ri_diskio_bytesread,
                handed_bytes: None,
            }
        } else {
            IoCounters::default()
        }
    }

    pub fn since(&self, earlier: &IoCounters) -> IoCounters {
        IoCounters {
            write_bytes: self.write_bytes.saturating_sub(earlier.write_bytes),
            read_bytes: self.read_bytes.saturating_sub(earlier.read_bytes),
            handed_bytes: match (self.handed_bytes, earlier.handed_bytes) {
                (Some(now), Some(then)) => Some(now.saturating_sub(then)),
                _ => None,
            },
        }
    }
}
