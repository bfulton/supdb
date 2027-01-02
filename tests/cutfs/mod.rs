//! A file layer of the tests' own that keeps, for each file and each
//! directory, only what a sync of it covered, and at a cut drops or tears
//! the rest.
//!
//! The layer sits under the whole test binary, not under a seam of the
//! library's: the binary defines the libc functions that write, sync or
//! change a directory (`write`, `pwrite64`, `fsync`, `rename`, ...), and
//! the static link binds every call in the binary to them, the library's
//! through its door and std's alike. So a store in the clear pays nothing
//! for it, and a sync nobody thought to route through the door is seen
//! as well. Each definition does its work through the raw system call.
//!
//! A session watches directories (`watch`). From then, in those trees:
//!
//! - an `fsync` or `fdatasync` of a file records the file's bytes as the
//!   bytes a crash keeps, and of a directory its names, each with the file
//!   it names (by inode and birth time, so a number reused names nothing
//!   of the file that held it);
//! - a write, a truncation, a sync, a rename, an unlink, a link and a
//!   `mkdir` is a step, numbered, with its call and path kept on a trail;
//!   after each call that changes names, the names of the directories it
//!   touched are kept, in order, until the directory's next sync.
//!
//! A cut (`cut_at` a step, before that step's call is made, or `cut_now`)
//! takes, with every other call of the layer held out, every directory's
//! names as synced, as each change since left them and as they stand, and
//! every file's bytes as synced and as they stand. `restore` then writes
//! one state a power cut could leave into the watched directories, once
//! the store is gone: under `Mode::Drop` the synced names and the synced
//! bytes; under `Mode::Tear` each directory's names as one of the states
//! its changes since the sync passed through, and each file's length its
//! synced one or its present one, each 512-byte sector of it from the
//! synced bytes, the present ones, the ones a write since the sync left
//! there and another wrote over, or zeros past the synced length: drawn
//! for each sector, for each page, or as a prefix, all but one page, the
//! whole file or none of it. A file
//! whose last name went since its directory's sync is laid the same way,
//! from its bytes as its name went.
//!
//! `taken` turns true as the cut starts, before anything is read: a call
//! that returned while it is still false returned before the cut, and
//! what its syncs covered is in it.
//!
//! # What a failed sync loses
//!
//! A test fails a call by a rule (`fault`), and the layer answers as Linux
//! does since 4.13, whose page cache records a writeback error on the file
//! (`errseq_t`) and not on the descriptor:
//!
//! - the pages dirty at the failure are lost: marked clean and dropped, so
//!   a crash after it keeps the bytes a sync covered before it, unless a
//!   later write dirties a page again and a later sync covers that;
//! - a sync that began before the failure and is still in flight covers
//!   what it read, as the device took it;
//! - every other description open on the file at the failure is owed the
//!   error, once, at its next sync, and one opened after it is owed nothing
//!   (`errseq_sample` at the open);
//! - the lost pages stay in the cache, clean, and a read finds them, until
//!   the file's pages are asked given back (`POSIX_FADV_DONTNEED`): from
//!   then a read finds what the device holds. A session may answer that ask
//!   and give back none (`Session::keep_pages`), as a file another process
//!   maps does. A lost page written again, whatever with, is covered by the
//!   next sync.
//!
//! What it does not model: a write through an open descriptor of a file
//! whose last name has gone, whose bytes are kept as they were then; a
//! sector's bytes between two of its rewrites past the last `KEPT_OVER`;
//! a journal's failed commit, which takes ext4 or
//! xfs read only, and the block layer's own retries. Nor a file's length
//! between two appends since its sync, only the synced one and the present
//! one; nor zeros inside the synced length, which a file cut short and
//! written again can read after a crash. A page a failed sync lost and a
//! mapping then wrote is told from one not written by its bytes, so one
//! given the same bytes again reads as lost.
//!
//! In two ways a directory here is kinder than a device's. A failed sync of
//! one loses nothing: its next good sync covers every name that stands,
//! where a kernel may drop the names and answer that sync `Ok`, so a test
//! of what the store keeps of such a failure leaves the names out itself
//! (`skip`). And a tear lays a directory as one of the states it passed
//! through, as a journal does, where ext4 without one can keep the later of
//! two new names and lose the earlier.
//!
//! The name of a watched directory in its parent is
//! outside the session and stands through every cut, and a watch is begun
//! over a tree at rest: a name made or removed as it begins is not the
//! layer's to have seen. `tests/kernel.rs`
//! holds the layer's answer beside a kernel's, on a device that fails
//! writes for one call's length (`scripts/kernel.sh`, by hand).
#![allow(dead_code)]

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};
use std::ffi::{CStr, OsString};
use std::os::fd::AsRawFd;
use std::os::raw::{c_char, c_int, c_long, c_uint, c_void};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirEntryExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant};

/// A file by identity: its inode number and its birth time, so that a
/// number freed and given to a new file is a new file.
type Id = (u64, i64, u32);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    id: Id,
    dir: bool,
}

type Listing = BTreeMap<OsString, Entry>;

#[derive(Default)]
struct DirLog {
    /// The names as the directory's last sync covered them.
    durable: Listing,
    /// The names after each change since, oldest first, each with the
    /// session's ticket when they were read.
    since: Vec<(u64, Listing)>,
    /// The names as they stand, kept by each call that changes them from
    /// the names it gave (`on_names`), not read from the directory: none
    /// until a call or a full listing first reads them.
    now: Option<Listing>,
}

/// What a cut took.
pub struct Cut {
    /// Each directory's states, the synced one first and the present one
    /// last, by path.
    dirs: BTreeMap<PathBuf, Vec<Listing>>,
    /// Each file's synced bytes and, where a name reaches it, its present
    /// ones.
    data: HashMap<Id, (Vec<u8>, Option<Vec<u8>>)>,
    /// The sectors written over since each file's last sync (`Over`).
    over: HashMap<Id, Overs>,
    /// Where each directory stands, by identity: one renamed since its
    /// parent's sync is laid under its old name with what its syncs covered.
    at: HashMap<Id, PathBuf>,
    /// The step the cut was taken before, and its call.
    pub step: u64,
    pub what: String,
    /// The trail as it stood at the cut: what a failure of the state it
    /// lays is read by, which a store run on past the cut would push out
    /// of the session's own.
    trail: Vec<String>,
}

/// How a restore reads a cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// What a sync covered and nothing else.
    Drop,
    /// What a sync covered, and of the rest what the seed's draws keep.
    Tear(u64),
    /// `Tear`, with a manifest slot whose bytes no sync has covered drawn
    /// again until it is torn (`tears_slot`): a matrix that is for a torn
    /// slot meets one at every such cut, and not where a draw falls so.
    TearSlot(u64),
}

impl Mode {
    /// The draws of a tear: each seed's its own. A seed taken with its
    /// low bit set would be its neighbour's, and two tears of a cut under
    /// seeds side by side one tear made twice.
    fn draws(self) -> Option<Rng> {
        match self {
            Mode::Drop => None,
            Mode::Tear(seed) | Mode::TearSlot(seed) => Some(Rng(seed << 1 | 1)),
        }
    }

    fn tears_slot(self) -> bool {
        matches!(self, Mode::TearSlot(_))
    }
}

/// The draws of one slot under `Mode::TearSlot`. A slot whose change is
/// inside one sector has no torn state, and is laid as the last drew it.
const SLOT_DRAWS: usize = 64;

/// A sync the layer is to take as not made, for a control: the call's
/// name and path, and the count of such calls before it in the session.
pub type Skip = Box<dyn FnMut(&str, &Path) -> bool + Send>;

/// A call the layer is to fail as a device would, by its name and path:
/// the errno it answers, and the call not made. A sync failed so leaves
/// its file's synced bytes as they were for the rest of the session, as
/// Linux marks the pages it could not write clean and drops them.
///
/// As Linux does: the pages dirty when the sync failed are lost for good,
/// and a page written again after it reaches the device at a later sync;
/// and the error is reported once more to each other description open on
/// the file when it was recorded, at its next sync, and to no description
/// opened after.
pub type Fault = Box<dyn FnMut(&str, &Path) -> Option<i32> + Send>;

/// A rule naming writes whose writeback fails (`Session::fail_writeback`),
/// as Linux's errseq has it (`errseq_sample`,
/// `file_check_and_advance_wb_err`):
///
/// 1. The write answers `Ok`; the error is recorded on the file and the
///    pages it wrote are lost unless written again.
/// 2. Every description open on the file at that moment is told the error
///    once, at its next sync.
/// 3. A description opened after the record is told it once only while no
///    description has been told yet; once one has, later opens answer `Ok`.
/// 4. The record lives with the file in memory, which only an open
///    description pins: when the last description on the file closes, the
///    layer drops the record -- the worst case, where the kernel drops the
///    inode and its error with it.
pub type WbFault = Box<dyn FnMut(&str, &Path) -> bool + Send>;

/// The calls a session counts as steps, by name and path
/// (`Session::count_only`).
pub type Counted = Box<dyn FnMut(&str, &Path) -> bool + Send>;

/// A writeback error recorded on a file: the descriptors open when it was
/// recorded, and whether any description has been told.
struct WbRecord {
    open_at: Vec<Desc>,
    told: bool,
}

/// A descriptor of this process: its number, and how many of that number
/// had closed as it was read. The next file opened is given the number of
/// one closed, so what is kept of a descriptor is kept by both.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Desc {
    fd: c_int,
    closed: u64,
}

/// The closes of each number while anything is watched. Held across each
/// close itself, the layer's own among them, and across a listing of what
/// is open (`open_on`), so that no number is listed as one descriptor and
/// counted as another. Taken after `STATE` where both are.
static CLOSES: Mutex<BTreeMap<c_int, u64>> = Mutex::new(BTreeMap::new());

fn closes() -> MutexGuard<'static, BTreeMap<c_int, u64>> {
    CLOSES.lock().unwrap_or_else(|e| e.into_inner())
}

/// `fd`, which the caller holds open, as the layer keeps it.
fn desc(fd: c_int) -> Desc {
    let closed = closes().get(&fd).copied().unwrap_or(0);
    Desc { fd, closed }
}

/// The descriptors `which` takes of those open, as each stands.
fn open_that(which: impl Fn(c_int) -> bool) -> Vec<Desc> {
    let closes = closes();
    std::fs::read_dir("/proc/self/fd")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<c_int>().ok())
        .filter(|&fd| which(fd))
        .map(|fd| Desc {
            fd,
            closed: closes.get(&fd).copied().unwrap_or(0),
        })
        .collect()
}

/// Their numbers, for the trail.
fn numbers(of: &[Desc]) -> Vec<c_int> {
    of.iter().map(|d| d.fd).collect()
}

/// The descriptors open on the file `id`.
fn open_on(id: Id) -> Vec<Desc> {
    open_that(|o| id_of_fd(o) == Some(id))
}

/// A seam a sync passes once its step is taken and before it takes its
/// ticket and reads what it is owed (`Session::before_ticket`), called
/// with the call's name and path outside every lock of the layer: a test
/// parks a sync there to widen a race with another's.
pub type Hook = Arc<dyn Fn(&str, &Path) + Send + Sync>;

/// A seam a sync passes with its answer, the errno it fails with or none,
/// and the descriptor it was made through (`same_description` says which
/// share one),
/// once the layer has given it and before the call returns to its caller
/// (`Session::after_sync`), outside every lock of the layer: a test parks
/// the thread there, between the kernel's verdict and what the caller
/// does with it.
pub type AfterHook = Arc<dyn Fn(&str, &Path, Option<i32>, c_int) + Send + Sync>;

/// A sector as it stood before a write went over it: the session's ticket
/// then and its bytes.
type Over = (u64, Vec<u8>);

/// A file's sectors written over since its last sync, by the sector's
/// number, each one's states in the order they were kept. By sector, since
/// a write looks its own sectors up under the layer's one lock: over one
/// list of a file's, a test that wrote many held every other test up.
type Overs = HashMap<usize, Vec<Over>>;

/// The states of one sector kept between two syncs of its file.
const KEPT_OVER: usize = 4;

struct Sess {
    roots: Vec<PathBuf>,
    dirs: HashMap<PathBuf, DirLog>,
    images: HashMap<Id, Vec<u8>>,
    /// The bytes of each file whose last name went, as they stood then,
    /// kept while a cut may still lay a name of it.
    gone: HashMap<Id, Vec<u8>>,
    /// The sectors written over since each file's last sync.
    over: HashMap<Id, Overs>,
    steps: u64,
    cut_at: Option<u64>,
    cut: Option<Cut>,
    taken: Arc<AtomicBool>,
    trail: Vec<String>,
    counted: Option<Counted>,
    skip: Option<Skip>,
    skipped: u64,
    fault: Option<Fault>,
    faults: u64,
    before_ticket: Option<Hook>,
    /// A seam a sync of a file passes in flight: its ticket taken and the
    /// bytes it covers read, the call itself not yet made
    /// (`Session::in_flight`).
    in_flight: Option<Hook>,
    /// A seam a sync of a file passes once its call has answered `0`,
    /// before what it covered is recorded (`Session::returned`).
    returned: Option<Hook>,
    /// Called outside the layer's lock as a sync begins, before its step
    /// is counted or its fault asked (`Session::before_sync`).
    before_sync: Option<Hook>,
    /// The roots stand as an overlay mount's (`Session::overlay`).
    overlay: bool,
    /// The bytes the roots' filesystem says it has and has free, where a test
    /// names them (`Session::counts`).
    counts: Option<(u64, u64)>,
    /// The writes whose writeback fails, and the errors recorded on files.
    writeback: Option<WbFault>,
    /// The pages a failure loses leave memory at the failure
    /// (`Session::evict_lost`), and the files whose pages did.
    evict: bool,
    evicted: u64,
    wb: HashMap<Id, WbRecord>,
    /// Called outside the layer's lock with a sync's answer, before it
    /// returns to its caller (`Session::after_sync`).
    after_sync: Option<AfterHook>,
    /// The names the last restore laid torn: bytes neither what a sync
    /// covered nor all of what was written, relative to their root.
    torn: Vec<String>,
    /// Each file a failed sync lost pages of: the bytes the device held and
    /// the file's own at the last such failure, the pages that differ
    /// between them lost unless written again since.
    lossy: HashMap<Id, (Vec<u8>, Vec<u8>)>,
    /// Whether an ask for a file's pages gives back none.
    keeps: bool,
    /// The files whose first ask gives back none and every one after it all,
    /// by the start of a name, and whether the first has come
    /// (`Session::keep_pages_once`).
    keeps_once: Option<(&'static str, bool)>,
    /// The answer to every `flock` of a file whose path ends so
    /// (`Session::refuse_lock`).
    no_lock: Option<(&'static str, i32)>,
    /// The bytes each sync in flight covers, by file, with its ticket: what
    /// it read as it began but for what a failure before it lost.
    inflight: HashMap<Id, Vec<(u64, Vec<u8>)>>,
    /// The descriptors open on a file when a sync of it failed through
    /// another, each owed the error at its next sync.
    owed: Vec<(Desc, Id, i32)>,
    /// A seam a failure passes with the descriptors open on its file listed
    /// and what each is owed not yet written (`Session::listed`).
    listed: Option<Hook>,
    /// A seam a close passes once what its descriptor is owed is dropped
    /// and before the kernel closes it (`Session::closing`).
    closing: Option<Hook>,
    syncs: u64,
    /// The sync that began last, by ticket, of each file and directory
    /// recorded.
    tick: u64,
    ticks: HashMap<Key, u64>,
    /// The calls that change names begun and not yet applied to `now`:
    /// a full listing is held to the kept names only while there are none.
    naming: u64,
    /// The full listings held to the kept names, and each that differed,
    /// with both, for the session's next call from the test to raise.
    compared: u64,
    differed: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Key {
    File(Id),
    Dir(PathBuf),
}

struct State {
    sessions: Vec<Option<Sess>>,
}

static ACTIVE: AtomicUsize = AtomicUsize::new(0);

/// The writeback errors recorded on files and not yet dropped, across
/// sessions: what `close` asks before anything else.
static WB_LIVE: AtomicUsize = AtomicUsize::new(0);

static STATE: Mutex<State> = Mutex::new(State {
    sessions: Vec::new(),
});
/// Held shared by every call of the layer in a watched tree for the length
/// of its system call, and alone by a cut, so that a cut reads no file in
/// the middle of a write to it.
static GATE: RwLock<()> = RwLock::new(());

thread_local! {
    static INSIDE: Cell<bool> = const { Cell::new(false) };
    /// The write this thread is making, or the room it asks for its file
    /// (`fallocate`): the descriptor, the offset where one is named, and the
    /// length.
    static WRITE: Cell<Option<(c_int, Option<i64>, usize)>> = const { Cell::new(None) };
}

/// The bytes the write, or the `fallocate`, a fault (`Session::fault`) is asked
/// about would add to its file's length: nothing for any other call.
pub fn grows() -> u64 {
    let Some((fd, at, n)) = WRITE.get() else {
        return 0;
    };
    let len = std::fs::metadata(format!("/proc/self/fd/{fd}")).map_or(0, |m| m.len());
    (write_at(fd, at, len) + n as u64).saturating_sub(len)
}

const TRAIL: usize = 4000;

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Runs `f` with the layer's own calls passed through, or `None` where this
/// thread is already inside the layer or is ending.
fn enter<R>(f: impl FnOnce() -> R) -> Option<R> {
    let was = INSIDE.try_with(|c| c.replace(true)).ok()?;
    if was {
        return None;
    }
    let r = f();
    let _ = INSIDE.try_with(|c| c.set(false));
    Some(r)
}

fn fd_path(fd: c_int) -> Option<PathBuf> {
    let p = std::fs::read_link(format!("/proc/self/fd/{fd}")).ok()?;
    let s = p.as_os_str().as_bytes();
    // A file unlinked while open: its bytes still read through the fd.
    let s = s.strip_suffix(b" (deleted)").unwrap_or(s);
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(s)))
}

/// `path` as the kernel resolves its parent, relative to `dirfd` where it
/// is relative.
fn resolve(dirfd: c_int, path: *const c_char) -> Option<PathBuf> {
    if path.is_null() {
        return None;
    }
    // SAFETY: the caller's path, a C string by the call's contract.
    let p = Path::new(std::ffi::OsStr::from_bytes(
        unsafe { CStr::from_ptr(path) }.to_bytes(),
    ));
    let full = if p.is_absolute() {
        p.to_path_buf()
    } else if dirfd == libc::AT_FDCWD {
        std::env::current_dir().ok()?.join(p)
    } else {
        fd_path(dirfd)?.join(p)
    };
    let name = full.file_name()?.to_owned();
    let parent = std::fs::canonicalize(full.parent()?).ok()?;
    Some(parent.join(name))
}

fn id_of(path: &Path) -> Option<Id> {
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    statx_id(libc::AT_FDCWD, &c, libc::AT_SYMLINK_NOFOLLOW)
}

/// Whether two descriptors of this process share one open file
/// description (`kcmp`), as a `dup` does and a second `open` does not.
pub fn same_description(a: c_int, b: c_int) -> bool {
    // SAFETY: kcmp of this process with itself, two descriptor numbers.
    unsafe {
        let p = libc::getpid();
        libc::syscall(libc::SYS_kcmp, p, p, 0 /* KCMP_FILE */, a, b) == 0
    }
}

/// The file a descriptor holds open, whatever its names.
fn id_of_fd(fd: c_int) -> Option<Id> {
    statx_id(fd, c"", libc::AT_EMPTY_PATH)
}

fn statx_id(dirfd: c_int, c: &CStr, flags: c_int) -> Option<Id> {
    // SAFETY: a zeroed buffer of statx's own type, all of whose fields are
    // integers.
    let mut st: libc::statx = unsafe { std::mem::zeroed() };
    // SAFETY: statx into that buffer, with a C string the caller holds.
    let r = unsafe {
        libc::syscall(
            libc::SYS_statx,
            dirfd,
            c.as_ptr(),
            flags,
            libc::STATX_INO | libc::STATX_BTIME,
            &mut st as *mut libc::statx,
        )
    };
    if r != 0 {
        return None;
    }
    let (s, n) = if st.stx_mask & libc::STATX_BTIME != 0 {
        (st.stx_btime.tv_sec, st.stx_btime.tv_nsec)
    } else {
        (0, 0)
    };
    Some((st.stx_ino, s, n))
}

/// The names in `dir` as it stands. A directory that is gone has none; a
/// listing that fails otherwise ends the test, naming it, as the layer's
/// reads of bytes do (`own_read`): taken as empty, the names a cut lays
/// were none.
fn list(dir: &Path) -> Listing {
    let mut out = Listing::new();
    let rd = if lied_to("the listing") {
        Err(std::io::Error::other("the liar's error"))
    } else {
        std::fs::read_dir(dir)
    };
    let rd = match rd {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return out,
        Err(e) => panic!(
            "cutfs: the layer's own read for the listing of {} failed: {e}; the names are not taken",
            dir.display()
        ),
    };
    for e in rd.flatten() {
        let p = e.path();
        let dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
        let id = id_of(&p).unwrap_or((e.ino(), 0, 0));
        out.insert(e.file_name(), Entry { id, dir });
    }
    out
}

/// A full listing of `d`, read as the directory stands, held to the names
/// the session keeps for it, where no call that changes names is between
/// its call and its update: a difference is kept, with both, for the test
/// to raise (`Session::check_names`). The kept names then follow the
/// directory, so one difference is told once.
fn hold_names(s: &mut Sess, d: &Path, full: &Listing) {
    if s.naming > 0 {
        return;
    }
    let Some(l) = s.dirs.get_mut(d) else { return };
    let Some(kept) = l.now.as_mut() else {
        l.now = Some(full.clone());
        return;
    };
    s.compared += 1;
    if kept != full {
        let show = |x: &Listing| {
            x.iter()
                .map(|(n, e)| {
                    format!(
                        "{} {:?}{}",
                        n.to_string_lossy(),
                        e.id,
                        if e.dir { "/" } else { "" }
                    )
                })
                .collect::<Vec<_>>()
                .join(", ")
        };
        s.differed.push(format!(
            "{}: the names kept [{}], the directory [{}]",
            d.display(),
            show(kept),
            show(full)
        ));
        *kept = full.clone();
    }
}

fn session_of(st: &State, p: &Path) -> Option<usize> {
    st.sessions.iter().position(|s| {
        s.as_ref()
            .is_some_and(|s| s.roots.iter().any(|r| p.starts_with(r)))
    })
}

/// The session whose tree holds `p`, if any.
fn find(p: &Path) -> Option<usize> {
    session_of(&state(), p)
}

/// Whether a call is one of those an open gives a file's cached pages back
/// by. They are no steps where no rule says what is (`Session::count_only`):
/// a cut before one leaves what a cut before the call after it leaves, and
/// how many there are is the kernel's to say, by the pages it has written
/// out, so that a call behind them would be a step of one number in one life
/// and of another in the next, and a matrix of cuts by number would miss it.
fn an_ask(what: &str) -> bool {
    what.starts_with("dropped") || what == "sync_file_range"
}

/// A step of session `sid`: counted, trailed, and the cut taken first
/// where it falls here.
fn step(sid: usize, what: &str, p: &Path) -> Option<i32> {
    let (cut, fault) = {
        let mut st = state();
        let s = st.sessions.get_mut(sid).and_then(|s| s.as_mut())?;
        let counted = s.counted.as_mut().map_or(!an_ask(what), |f| f(what, p));
        s.steps += u64::from(counted);
        if s.trail.len() >= TRAIL {
            s.trail.drain(..TRAIL / 2);
        }
        // SAFETY: gettid reads this thread's id.
        let tid = unsafe { libc::syscall(libc::SYS_gettid) };
        let n = if counted {
            format!("s{}", s.steps)
        } else {
            "-".into()
        };
        s.trail.push(format!("{n} t{tid} {what} {}", p.display()));
        let fault = match s.fault.as_mut() {
            Some(f) => f(what, p),
            None => None,
        };
        if let Some(e) = fault {
            s.faults += 1;
            s.trail
                .push(format!("   (the layer fails this {what} with errno {e})"));
        }
        let cut = if counted && s.cut_at == Some(s.steps) && s.cut.is_none() {
            s.cut_at = None;
            Some((s.steps, format!("{what} {}", p.display())))
        } else {
            None
        };
        (cut, fault)
    };
    if let Some((n, what)) = cut {
        take(sid, n, what);
    }
    fault
}

/// What a sync covers of a file a failed sync lost pages of: each page
/// written again since the failure as it stands, and each page dirty at the
/// failure and not written since as it was synced before. A call that writes
/// a page says so (`dirty_again`); one a mapping wrote is told by its bytes,
/// which differ from those of the failure. Where the cache kept its pages
/// (`Session::keep_pages`), a page whose first write is the one that failed
/// stays as it was synced, zeroes, whatever was written over it since: ext4
/// leaves its block marked unwritten while the page counts as mapped, and a
/// later sync of the file answers `Ok` over it. A file made anew has no such
/// page.
fn past_loss(synced: &[u8], at: &[u8], now: Vec<u8>, kept: bool) -> Vec<u8> {
    const PAGE: usize = 4096;
    let page = |b: &[u8], i: usize| -> Vec<u8> {
        let mut p = vec![0u8; PAGE];
        if i < b.len() {
            let n = (b.len() - i).min(PAGE);
            p[..n].copy_from_slice(&b[i..i + n]);
        }
        p
    };
    let mut out = now.clone();
    let mut i = 0;
    while i < now.len() {
        let (c, l, d) = (page(&now, i), page(at, i), page(synced, i));
        let stuck = kept && d.iter().all(|&b| b == 0);
        if l != d && (c == l || stuck) {
            let n = (now.len() - i).min(PAGE);
            out[i..i + n].copy_from_slice(&d[..n]);
        }
        i += PAGE;
    }
    out
}

/// The layer's own read of a file's bytes, for the image a step records:
/// a read that fails ends the test, naming the call, since an image not
/// taken laid the file as of an older one and a test read a value the
/// engine had synced as lost. A path that names no file any more
/// (`absent`, for a read by name) is an absence, not a failure.
fn own_read(call: &str, p: &Path, absent: bool) -> Option<Vec<u8>> {
    let read = if lied_to(call) {
        Err(std::io::Error::other("the liar's error"))
    } else {
        std::fs::read(p)
    };
    match read {
        Ok(b) => Some(b),
        Err(e) if absent && e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => panic!(
            "cutfs: the layer's own read for {call} of {} failed: {e}; the image is not taken",
            p.display()
        ),
    }
}

/// A test's liar (`CUTFS_LIAR`, in a child process of its own): the
/// layer's own read for the call it names fails, so that a read no real
/// failure reaches first is held to ending the test.
fn lied_to(call: &str) -> bool {
    static LIAR: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    LIAR.get_or_init(|| std::env::var("CUTFS_LIAR").ok())
        .as_deref()
        .is_some_and(|l| l == call)
}

/// `own_read` of what descriptor `fd` names: it is open, so nothing is
/// absent.
fn own_read_fd(call: &str, fd: c_int) -> Vec<u8> {
    let p = format!("/proc/self/fd/{fd}");
    own_read(call, Path::new(&p), false).unwrap_or_default()
}

/// `-1` with `errno` set to `e`, as a failed call answers.
fn failed(e: i32) -> c_long {
    // SAFETY: this thread's own errno.
    unsafe { *libc::__errno_location() = e };
    -1
}

fn take(sid: usize, n: u64, what: String) {
    let _g = GATE.write().unwrap_or_else(|e| e.into_inner());
    let mut st = state();
    let Some(s) = st.sessions.get_mut(sid).and_then(|s| s.as_mut()) else {
        return;
    };
    if s.cut.is_some() {
        return;
    }
    s.taken.store(true, Ordering::SeqCst);
    let mut cut = Cut {
        dirs: BTreeMap::new(),
        data: HashMap::new(),
        over: s.over.clone(),
        at: HashMap::new(),
        step: n,
        what,
        trail: s.trail.clone(),
    };
    // The trees as they stand.
    let mut now: BTreeMap<PathBuf, Listing> = BTreeMap::new();
    let mut paths: HashMap<Id, PathBuf> = HashMap::new();
    for r in s.roots.clone() {
        walk(&r, &mut now, &mut paths);
    }
    for (d, l) in &now {
        let below = l.iter().filter(|(_, e)| e.dir);
        cut.at.extend(below.map(|(n, e)| (e.id, d.join(n))));
        hold_names(s, d, l);
    }
    let mut keys: Vec<PathBuf> = s.dirs.keys().cloned().collect();
    keys.extend(now.keys().cloned());
    keys.sort();
    keys.dedup();
    for d in keys {
        let mut states = Vec::new();
        match s.dirs.get(&d) {
            Some(l) => {
                states.push(l.durable.clone());
                states.extend(l.since.iter().map(|(_, x)| x.clone()));
            }
            None => states.push(Listing::new()),
        }
        states.push(now.get(&d).cloned().unwrap_or_default());
        for l in &states {
            for e in l.values().filter(|e| !e.dir) {
                cut.data.entry(e.id).or_insert_with(|| {
                    // The last sync that returned, and no sync in flight
                    // (`covered` is a failure's): a sync the cut finds in
                    // flight has answered nothing, and what it was to
                    // cover is what stands now, laid or not as the mode
                    // lays any byte no sync covers.
                    let synced = s.images.get(&e.id).cloned().unwrap_or_default();
                    let present = paths
                        .get(&e.id)
                        .and_then(|p| own_read("the cut", p, true))
                        .or_else(|| s.gone.get(&e.id).cloned());
                    (synced, present)
                });
            }
        }
        cut.dirs.insert(d, states);
    }
    s.cut = Some(cut);
}

fn walk(d: &Path, now: &mut BTreeMap<PathBuf, Listing>, paths: &mut HashMap<Id, PathBuf>) {
    let l = list(d);
    for (name, e) in &l {
        let p = d.join(name);
        if e.dir {
            walk(&p, now, paths);
        } else {
            paths.entry(e.id).or_insert(p);
        }
    }
    now.insert(d.to_path_buf(), l);
}

/// A call on a descriptor that changes a file's bytes: a step where the
/// file is in a watched tree, and its call made under the gate.
fn on_fd(fd: c_int, what: &str, real: impl FnOnce() -> c_long) -> c_long {
    on_fd_over(fd, what, None, real)
}

/// `on_fd` of a write of `n` bytes at `at`, or where the descriptor
/// stands: the sectors it goes over are kept first (`Over`).
fn on_fd_over(
    fd: c_int,
    what: &str,
    span: Option<(Option<i64>, usize)>,
    real: impl FnOnce() -> c_long,
) -> c_long {
    if ACTIVE.load(Ordering::Acquire) == 0 {
        return real();
    }
    let watched = enter(|| {
        let p = fd_path(fd)?;
        let sid = find(&p)?;
        if let Some((at, n)) = span {
            WRITE.set(Some((fd, at, n)));
        }
        let fault = step(sid, what, &p);
        WRITE.set(None);
        Some(fault)
    })
    .flatten();
    match watched {
        Some(Some(e)) => failed(e),
        Some(None) => {
            let _g = GATE.read().unwrap_or_else(|e| e.into_inner());
            if let Some((at, n)) = span {
                enter(|| keep_over(fd, at, n));
            }
            let r = real();
            if r >= 0 && writes(what) {
                // What the call left in `errno`, which the record below
                // would move.
                // SAFETY: this thread's own errno.
                let errno = unsafe { *libc::__errno_location() };
                enter(|| {
                    written_again(fd, span.and_then(|(at, _)| at), r as usize);
                    writeback_failed(fd, what);
                });
                // SAFETY: as above.
                unsafe { *libc::__errno_location() = errno };
            }
            r
        }
        None => real(),
    }
}

/// Where a write at `at`, or where the descriptor stands, begins in its file
/// of `len` bytes.
fn write_at(fd: c_int, at: Option<i64>, len: u64) -> u64 {
    match at {
        Some(at) => at as u64,
        // SAFETY: two calls that move nothing and take no pointer.
        None if unsafe { libc::fcntl(fd, libc::F_GETFL) } & libc::O_APPEND != 0 => len,
        // SAFETY: as above.
        None => unsafe { libc::syscall(libc::SYS_lseek, fd, 0, libc::SEEK_CUR) }.max(0) as u64,
    }
}

/// The sectors a write of `n` bytes is about to go over, kept as they
/// stand where the file's last sync did not leave them so.
fn keep_over(fd: c_int, at: Option<i64>, n: usize) {
    use std::os::unix::fs::FileExt;
    let Some(id) = id_of_fd(fd) else { return };
    let Ok(f) = std::fs::File::open(format!("/proc/self/fd/{fd}")) else {
        return;
    };
    let len = f.metadata().map_or(0, |m| m.len());
    let at = write_at(fd, at, len);
    let from = at / SECTOR as u64 * SECTOR as u64;
    let to = (at + n as u64).div_ceil(SECTOR as u64) * SECTOR as u64;
    let to = to.min(len);
    if from >= to {
        return;
    }
    let mut was = vec![0u8; (to - from) as usize];
    if f.read_exact_at(&mut was, from).is_err() {
        return;
    }
    let Some(p) = fd_path(fd) else { return };
    let mut st = state();
    let Some(sid) = session_of(&st, &p) else {
        return;
    };
    let Some(s) = st.sessions.get_mut(sid).and_then(|s| s.as_mut()) else {
        return;
    };
    s.tick += 1;
    let t = s.tick;
    let synced = s.images.get(&id).map_or(&[][..], |b| b);
    let kept = s.over.entry(id).or_default();
    for (i, bytes) in was.chunks(SECTOR).enumerate() {
        let sector = from as usize / SECTOR + i;
        let mut b = vec![0u8; SECTOR];
        b[..bytes.len()].copy_from_slice(bytes);
        let mut old = vec![0u8; SECTOR];
        if let Some(o) = synced.get(sector * SECTOR..) {
            let n = o.len().min(SECTOR);
            old[..n].copy_from_slice(&o[..n]);
        }
        if b == old {
            continue;
        }
        let states = kept.entry(sector).or_default();
        if states.iter().any(|o| o.1 == b) {
            continue;
        }
        if states.len() >= KEPT_OVER {
            states.remove(0);
        }
        states.push((t, b));
    }
}

/// Whether a call writes a file's bytes: the writes, and the kernel's own
/// copies into a file (`copy_file_range`, `sendfile`, `splice`), each a write of the
/// file it copies into.
fn writes(what: &str) -> bool {
    what.contains("write") || what == "copy_file_range" || what == "sendfile" || what == "splice"
}

/// A name change of `name` the session's rule names: its directory's
/// writeback fails, recorded on the directory as `WbFault` says. No bytes
/// are taken: what a directory's sync covers is its names, which the layer
/// keeps by its listings (`DirLog`).
fn dir_writeback_failed(s: &mut Sess, name: &Path, what: &str) {
    let Some(rule) = s.writeback.as_mut() else {
        return;
    };
    if !rule(what, name) {
        return;
    }
    let Some(dir) = name.parent() else {
        return;
    };
    let Some(id) = id_of(dir) else { return };
    let open_at = open_on(id);
    for &o in &open_at {
        s.owed.push((o, id, libc::EIO));
    }
    s.trail.push(format!(
        "   (the layer fails the writeback of {} at this {what}: told to the descriptors {:?})",
        dir.display(),
        numbers(&open_at)
    ));
    if s.wb
        .insert(
            id,
            WbRecord {
                open_at,
                told: false,
            },
        )
        .is_none()
    {
        WB_LIVE.fetch_add(1, Ordering::AcqRel);
    }
}

/// The bytes of file `id` that a sync which answers `Ok` has read, as a
/// failure made now finds them: the newest of the last sync that returned
/// and of each still in flight, by the ticket it began under. A sync in
/// flight began before the failure, is owed nothing of it and answers
/// `Ok`, so what it read is on the device; one that began after it did
/// and has returned read all of that and more. Taken from the newest in
/// flight wherever one was, the bytes a later sync had covered and
/// returned over were laid as lost: under load a store in one file has
/// fdatasyncs of its data file in flight across a hundred steps.
fn covered(s: &Sess, id: Id) -> Vec<u8> {
    let done = s
        .images
        .get(&id)
        .map(|b| (s.ticks.get(&Key::File(id)).copied().unwrap_or(0), b));
    let flying = s
        .inflight
        .get(&id)
        .and_then(|v| v.iter().max_by_key(|(t, _)| *t))
        .map(|(t, b)| (*t, b));
    match (done, flying) {
        (Some((td, d)), Some((tf, f))) => {
            if tf > td {
                f.clone()
            } else {
                d.clone()
            }
        }
        (Some((_, b)), None) | (None, Some((_, b))) => b.clone(),
        (None, None) => Vec::new(),
    }
}

/// The files in `d` itself, one path a file: a second name of one is the
/// first's bytes laid again, which changes nothing.
fn list_files(d: &Path) -> Vec<PathBuf> {
    list(d)
        .into_iter()
        .filter(|(_, e)| !e.dir)
        .map(|(n, _)| d.join(n))
        .collect()
}

/// The pages of `fd`'s file a failure lost, gone from memory: each page
/// of `now` that differs from what the device holds laid back to it, in
/// place, so that every mapping of the file reads it. The length stays,
/// as the kernel's does, which the inode in memory holds.
fn evict(s: &mut Sess, fd: c_int, synced: &[u8], now: &[u8]) {
    if s.evict {
        let by_fd = PathBuf::from(format!("/proc/self/fd/{fd}"));
        s.evicted += u64::from(lay_lost(&by_fd, synced, now, now));
    }
}

/// The pages of `p`'s file that are lost, `at` its bytes at the failure and
/// `now` its bytes as they stand, laid back to what the device holds:
/// whether any was.
fn lay_lost(p: &Path, synced: &[u8], at: &[u8], now: &[u8]) -> bool {
    use std::os::unix::fs::FileExt;
    let laid = past_loss(synced, at, now.to_vec(), false);
    if laid == now {
        return false;
    }
    // By an open of its own: the caller's may be one that only reads, or
    // appends.
    let f = std::fs::OpenOptions::new()
        .write(true)
        .open(p)
        .expect("the layer's own open of a file whose pages are lost");
    f.write_all_at(&laid, 0)
        .expect("the layer's own write of what the device holds");
    true
}

/// A write the session's rule names: its writeback fails, recorded on the
/// file as `WbFault` says.
fn writeback_failed(fd: c_int, what: &str) {
    let Some(p) = fd_path(fd) else { return };
    let Some(id) = id_of_fd(fd) else { return };
    let mut st = state();
    let Some(sid) = session_of(&st, &p) else {
        return;
    };
    let Some(s) = st.sessions.get_mut(sid).and_then(|s| s.as_mut()) else {
        return;
    };
    let Some(rule) = s.writeback.as_mut() else {
        return;
    };
    if !rule(what, &p) {
        return;
    }
    writeback_lost(s, fd, id, what, libc::EIO);
}

/// The writeback of `fd`'s file failed with `e` behind a call that has
/// answered: the pages dirty now are lost, and every description open on
/// the file, `fd`'s too, is owed the error, or, where none hears it, the
/// first sync through one opened after it (`WbRecord`).
fn writeback_lost(s: &mut Sess, fd: c_int, id: Id, what: &str, e: i32) {
    let now = own_read_fd(what, fd);
    let open_at = open_on(id);
    // What no sync that answers `Ok` had read is lost, as at a failed
    // sync (`covered`).
    let synced = covered(s, id);
    evict(s, fd, &synced, &now);
    s.lossy.insert(id, (synced, now));
    for &o in &open_at {
        s.owed.push((o, id, e));
    }
    s.trail.push(format!(
        "   (the layer fails the writeback of this {what}: told to the descriptors {:?})",
        numbers(&open_at)
    ));
    if s.wb
        .insert(
            id,
            WbRecord {
                open_at,
                told: false,
            },
        )
        .is_none()
    {
        WB_LIVE.fetch_add(1, Ordering::AcqRel);
    }
}

/// A sync of `fd` failed with `e`: the pages dirty now are lost, and every
/// other description open on the file is owed the error.
fn lose(sid: usize, fd: c_int, e: i32) {
    enter(|| {
        let Some(id) = id_of_fd(fd) else { return };
        // A directory has no bytes of its own to lose here: its names
        // are the listing's (`hold_names`).
        let dir = std::fs::metadata(format!("/proc/self/fd/{fd}")).is_ok_and(|m| m.is_dir());
        let now = if dir {
            Vec::new()
        } else {
            own_read_fd("a sync's fault", fd)
        };
        let mut st = state();
        // Another description, not a duplicate of this one: the kernel
        // reports the error once to a description, and this call is its
        // report to the one `fd` shares with its dups.
        let mut others = open_on(id);
        others.retain(|o| o.fd != fd && !same_description(o.fd, fd));
        if let Some(s) = st.sessions.get_mut(sid).and_then(|s| s.as_mut()) {
            let synced = covered(s, id);
            evict(s, fd, &synced, &now);
            s.lossy.insert(id, (synced, now));
            if let (Some(h), Some(p)) = (&s.listed, fd_path(fd)) {
                h("a sync's fault", &p);
            }
            for o in others {
                s.owed.push((o, id, e));
            }
        }
    });
}

/// The error a sync of `id` through `fd` is owed, taken: the one a failed
/// sync through another description, or a failed writeback, left this one,
/// or a writeback error no description has been told of where `fd` was
/// opened after it (`WbRecord`), told once.
fn owed_error(s: &mut Sess, fd: c_int, id: Id, what: &str) -> Option<i32> {
    let me = desc(fd);
    // One closed since it was owed is no descriptor, whatever its number is
    // now: this one was opened behind the close.
    s.owed.retain(|&(o, x, _)| x != id || desc(o.fd) == o);
    if let Some(i) = s
        .owed
        .iter()
        .position(|&(o, x, _)| x == id && (o == me || same_description(o.fd, fd)))
    {
        let (_, _, e) = s.owed.remove(i);
        // Told once to the description: its dups are told by this report
        // too.
        s.owed
            .retain(|&(o, x, _)| !(x == id && same_description(o.fd, fd)));
        if let Some(r) = s.wb.get_mut(&id) {
            r.told = true;
        }
        s.trail.push(format!(
            "   (this {what} is owed errno {e} by a failed sync of the file)"
        ));
        return Some(e);
    }
    let r = s.wb.get_mut(&id)?;
    if r.told || r.open_at.contains(&me) {
        return None;
    }
    r.told = true;
    s.trail.push(format!(
        "   (this {what}, of a description opened after a writeback error no one was told of, is told it)"
    ));
    Some(libc::EIO)
}

/// The session's hook called as the sync `what` of `fd` begins
/// (`Session::before_sync`).
fn begins(fd: c_int, what: &str) {
    let early = enter(|| {
        let p = fd_path(fd)?;
        let sid = find(&p)?;
        let st = state();
        let h = st.sessions.get(sid)?.as_ref()?.before_sync.clone()?;
        Some((h, p))
    })
    .flatten();
    if let Some((h, p)) = early {
        h(what, &p);
    }
}

/// A `sync_file_range`. With a wait (`SYNC_FILE_RANGE_WAIT_BEFORE` or
/// `_AFTER`) it is a step named `sync_file_range` that reads the file's
/// writeback error as an `fsync` does: a rule's failure of it loses what a
/// failed sync loses (`lose`) and is its answer, and it answers an error
/// owed this description (`owed_error`). With none it only starts a
/// writeback, a step named `writeback`: Linux answers it before the device
/// has answered anything, so a rule's failure of it is the writeback
/// failing behind it (`writeback_lost`) -- the call answers `0`. Nothing
/// is recorded as kept either way: the call asks the device for no flush,
/// so it promises nothing a crash keeps.
fn on_range(fd: c_int, flags: c_uint, real: impl FnOnce() -> c_long) -> c_long {
    if ACTIVE.load(Ordering::Acquire) == 0 {
        return real();
    }
    let waits = flags & (libc::SYNC_FILE_RANGE_WAIT_BEFORE | libc::SYNC_FILE_RANGE_WAIT_AFTER) != 0;
    let what = if waits {
        "sync_file_range"
    } else {
        "writeback"
    };
    if waits {
        begins(fd, what);
    }
    let at = enter(|| {
        let p = fd_path(fd)?;
        let sid = find(&p)?;
        let fault = step(sid, what, &p);
        Some((sid, fault))
    })
    .flatten();
    let Some((sid, fault)) = at else {
        return real();
    };
    let overlay = |s: &mut Sess| s.overlay;
    if waits
        && enter(|| state().sessions.get_mut(sid)?.as_mut().map(overlay)).flatten() == Some(true)
    {
        return 0;
    }
    if let Some(e) = fault {
        if waits {
            // A system without the call says so and touches nothing.
            if e != libc::ENOSYS && e != libc::EINVAL {
                lose(sid, fd, e);
            }
            return failed(e);
        }
        enter(|| {
            let Some(id) = id_of_fd(fd) else { return };
            let mut st = state();
            if let Some(s) = st.sessions.get_mut(sid).and_then(|s| s.as_mut()) {
                writeback_lost(s, fd, id, what, e);
            }
        });
        return 0;
    }
    if waits {
        let owed = enter(|| {
            let id = id_of_fd(fd)?;
            let mut st = state();
            let s = st.sessions.get_mut(sid).and_then(|s| s.as_mut())?;
            owed_error(s, fd, id, what)
        })
        .flatten();
        if let Some(e) = owed {
            return failed(e);
        }
    }
    let _g = GATE.read().unwrap_or_else(|e| e.into_inner());
    real()
}

/// An `fsync` or `fdatasync`: a step, and where it succeeds what it covered
/// recorded as what a crash keeps.
fn on_sync(fd: c_int, what: &str, real: impl FnOnce() -> c_long) -> c_long {
    if ACTIVE.load(Ordering::Acquire) == 0 {
        return real();
    }
    let after = enter(|| {
        let p = fd_path(fd)?;
        let sid = find(&p)?;
        let st = state();
        let h = st.sessions.get(sid)?.as_ref()?.after_sync.clone()?;
        Some((h, p))
    })
    .flatten();
    let r = on_sync_answered(fd, what, real);
    if let Some((h, p)) = after {
        // What the call left in `errno`, which the hook may move.
        // SAFETY: this thread's own errno.
        let errno = unsafe { *libc::__errno_location() };
        h(what, &p, (r != 0).then_some(errno), fd);
        // SAFETY: as above.
        unsafe { *libc::__errno_location() = errno };
    }
    r
}

/// `on_sync` up to the answer the call returns with.
fn on_sync_answered(fd: c_int, what: &str, real: impl FnOnce() -> c_long) -> c_long {
    begins(fd, what);
    let at = enter(|| {
        let p = fd_path(fd)?;
        let sid = find(&p)?;
        let fault = step(sid, what, &p);
        Some((sid, p, fault))
    })
    .flatten();
    let Some((sid, p, fault)) = at else {
        return real();
    };
    if let Some(e) = fault {
        lose(sid, fd, e);
        return failed(e);
    }
    let hook = enter(|| {
        let st = state();
        st.sessions
            .get(sid)
            .and_then(|s| s.as_ref())
            .and_then(|s| s.before_ticket.clone())
    })
    .flatten();
    if let Some(h) = hook {
        h(what, &p);
    }
    let mut gate = Some(GATE.read().unwrap_or_else(|e| e.into_inner()));
    // What the sync covers is what stood as it began, read under the
    // session's lock with a ticket, so that of two syncs of one file the
    // one that began later is the one kept, whichever returns last. The
    // error owed this description since another's sync failed is read
    // under the same hold of the lock as the ticket: a sync is before a
    // failure on both counts or after it on both, owed nothing and
    // covering what it read, or owed the error and covering what the
    // failure did not lose -- never the second's bytes with the first's
    // answer. What an earlier failure lost is out of the bytes from here, so
    // a failure made while this sync is in flight takes nothing from them.
    let seen = enter(|| {
        let mut st = state();
        let id = id_of_fd(fd);
        let ticket = match st.sessions.get_mut(sid).and_then(|s| s.as_mut()) {
            Some(s) => {
                if let Some(e) = id.and_then(|id| owed_error(s, fd, id, what)) {
                    return Err(e);
                }
                s.tick += 1;
                s.tick
            }
            None => 0,
        };
        let is_dir = std::fs::metadata(format!("/proc/self/fd/{fd}"))
            .map(|m| m.is_dir())
            .unwrap_or(false);
        let seen = if is_dir {
            let full = list(&p);
            if let Some(s) = st.sessions.get_mut(sid).and_then(|s| s.as_mut()) {
                hold_names(s, &p, &full);
            }
            (true, None, Some(full))
        } else {
            let mut bytes = own_read_fd(what, fd);
            if let (Some(id), Some(s)) = (id, st.sessions.get_mut(sid).and_then(|s| s.as_mut())) {
                if let Some((synced, at)) = s.lossy.get(&id) {
                    bytes = past_loss(synced, at, bytes, s.keeps);
                }
                let held = s.inflight.entry(id).or_default();
                held.push((ticket, bytes.clone()));
            }
            (false, id.map(|id| (id, bytes)), None)
        };
        drop(st);
        Ok((ticket, seen))
    });
    let seen = match seen {
        Some(Err(e)) => return failed(e),
        Some(Ok(x)) => Some(x),
        None => None,
    };
    if matches!(&seen, Some((_, (false, _, _)))) {
        let hook = enter(|| {
            let st = state();
            st.sessions
                .get(sid)
                .and_then(|s| s.as_ref())
                .and_then(|s| s.in_flight.clone())
        })
        .flatten();
        if let Some(h) = hook {
            // Outside the gate, which is the whole process's: a test that
            // holds a sync here would hold every cut of every session
            // behind it, and every call of the process behind the cut that
            // waits (a second seal's write never made, in one run of a
            // thousand beside another test's cut). The sync makes no call
            // while it is held, and takes the gate again for its own.
            drop(gate.take());
            h(what, &p);
            gate = Some(GATE.read().unwrap_or_else(|e| e.into_inner()));
        }
    }
    let r = real();
    // In flight until what it covered is recorded, under the one hold of
    // the session's lock that records it below: a failure that falls
    // between the call's return and that record still finds the sync among
    // those in flight (`covered`). Taken off the list here, at the return,
    // it was in neither place for that stretch, a failed sync of another
    // description laid what it had read as lost, and the next sync to
    // return was laid over that loss (`past_loss`), over a page whose own
    // sync had answered `Ok`.
    let flying = match &seen {
        Some((ticket, (_, Some((id, _)), _))) => Some((*ticket, *id)),
        _ => None,
    };
    let landed = |s: &mut Sess| {
        if let Some((ticket, id)) = flying {
            if let Some(v) = s.inflight.get_mut(&id) {
                v.retain(|(t, _)| *t != ticket);
            }
        }
    };
    if r != 0 {
        enter(|| {
            let mut st = state();
            if let Some(s) = st.sessions.get_mut(sid).and_then(|s| s.as_mut()) {
                landed(s);
            }
        });
        return r;
    }
    if matches!(&seen, Some((_, (false, _, _)))) {
        let hook = enter(|| {
            let st = state();
            st.sessions
                .get(sid)
                .and_then(|s| s.as_ref())
                .and_then(|s| s.returned.clone())
        })
        .flatten();
        if let Some(h) = hook {
            // Outside the gate, as the seam in flight is.
            drop(gate.take());
            h(what, &p);
            gate = Some(GATE.read().unwrap_or_else(|e| e.into_inner()));
        }
    }
    let after = if std::env::var("CUTFS_DEBUG").is_ok() {
        enter(|| std::fs::read(format!("/proc/self/fd/{fd}")).ok()).flatten()
    } else {
        None
    };
    if let Some((ticket, (is_dir, file, names))) = seen {
        if let (Some(a), Some((id, b))) = (&after, &file) {
            if a != b {
                let mut st = state();
                if let Some(s) = st.sessions.get_mut(sid).and_then(|s| s.as_mut()) {
                    s.trail.push(format!(
                        "   (moved under the {what} of {}: {} bytes before, {} after, id {id:?})",
                        p.display(),
                        b.len(),
                        a.len()
                    ));
                }
            } else {
                let mut st = state();
                if let Some(s) = st.sessions.get_mut(sid).and_then(|s| s.as_mut()) {
                    s.trail.push(format!(
                        "   ({what} of {}: {} bytes, id {id:?})",
                        p.display(),
                        b.len()
                    ));
                }
            }
        }
        let mut st = state();
        if let Some(s) = st.sessions.get_mut(sid).and_then(|s| s.as_mut()) {
            landed(s);
            s.syncs += 1;
            let skip = match s.skip.as_mut() {
                Some(f) => f(what, &p),
                None => false,
            };
            if skip {
                s.skipped += 1;
                s.trail
                    .push(format!("   (the layer takes this {what} as not made)"));
            } else if is_dir {
                let newer = s
                    .ticks
                    .get(&Key::Dir(p.clone()))
                    .is_none_or(|&t| t < ticket);
                if newer {
                    s.ticks.insert(Key::Dir(p.clone()), ticket);
                    let l = s.dirs.entry(p.clone()).or_default();
                    let names = names.unwrap_or_default();
                    // The changes read before this sync began are covered;
                    // those after it are not.
                    l.since.retain(|(t, _)| *t > ticket);
                    l.durable = names;
                    let named = |id: &Id| {
                        s.dirs.values().any(|l| {
                            std::iter::once(&l.durable)
                                .chain(l.since.iter().map(|(_, x)| x))
                                .any(|x| x.values().any(|e| e.id == *id))
                        })
                    };
                    let stale: Vec<Id> = s.gone.keys().filter(|id| !named(id)).copied().collect();
                    for id in stale {
                        s.gone.remove(&id);
                    }
                }
            } else if let Some((id, bytes)) = file {
                if s.ticks.get(&Key::File(id)).is_none_or(|&t| t < ticket) {
                    s.ticks.insert(Key::File(id), ticket);
                    s.images.insert(id, bytes);
                    if let Some(v) = s.over.get_mut(&id) {
                        v.retain(|_, states| {
                            states.retain(|o| o.0 > ticket);
                            !states.is_empty()
                        });
                    }
                }
            }
        }
    }
    // The gate held to here, as it was: the record above is the call's.
    drop(gate);
    r
}

/// A call that changes names: a step for each watched path, its call made
/// under the gate, and the names of each directory it touched kept after.
/// A rule's failure of a step (`Fault`) is the call's answer, and the call
/// is not made.
fn on_names(what: &str, paths: &[Option<PathBuf>], real: impl FnOnce() -> c_long) -> c_long {
    if ACTIVE.load(Ordering::Acquire) == 0 {
        return real();
    }
    let hit = enter(|| {
        let mut hit: Vec<(usize, PathBuf)> = Vec::new();
        // A path in a watched tree, not a watched directory itself, whose
        // parent is outside every tree.
        for p in paths.iter().flatten() {
            if let Some(sid) = p.parent().and_then(find) {
                if let Some(e) = step(sid, what, p) {
                    return Err(e);
                }
                hit.push((sid, p.clone()));
            }
        }
        Ok(hit)
    })
    .unwrap_or(Ok(Vec::new()));
    let hit = match hit {
        Ok(hit) => hit,
        Err(e) => return failed(e),
    };
    if hit.is_empty() {
        return real();
    }
    let mut sids: Vec<usize> = hit.iter().map(|(sid, _)| *sid).collect();
    sids.sort_unstable();
    sids.dedup();
    enter(|| {
        let mut st = state();
        for sid in &sids {
            if let Some(s) = st.sessions.get_mut(*sid).and_then(|s| s.as_mut()) {
                s.naming += 1;
            }
        }
    });
    let _g = GATE.read().unwrap_or_else(|e| e.into_inner());
    // The file that loses a name by the call, with its bytes: the one
    // unlinked, or the one renamed over. A name it keeps outside the
    // watched trees is one a cut does not look under.
    let losing = match what {
        "unlink" | "unlinkat" => hit.first(),
        "rename" if paths.iter().flatten().count() == 2 => hit.last(),
        _ => None,
    };
    let losing = losing.and_then(|(sid, p)| {
        enter(|| {
            let m = std::fs::symlink_metadata(p).ok()?;
            if !m.is_file() {
                return None;
            }
            Some((*sid, id_of(p)?, own_read(what, p, true)?))
        })
        .flatten()
    });
    let r = real();
    // What the call left in `errno`, which the reads below would move.
    // SAFETY: this thread's own errno.
    let errno = unsafe { *libc::__errno_location() };
    enter(|| {
        let mut st = state();
        if let (0, Some((sid, id, bytes))) = (r, losing) {
            // A rename of a file over its other name takes neither.
            if !hit.iter().any(|(_, p)| id_of(p) == Some(id)) {
                if let Some(s) = st.sessions.get_mut(sid).and_then(|s| s.as_mut()) {
                    s.gone.insert(id, bytes);
                }
            }
        }
        if let (0, "rename", [Some(from), Some(to)]) = (r, what, paths) {
            for sid in &sids {
                if let Some(s) = st.sessions.get_mut(*sid).and_then(|s| s.as_mut()) {
                    move_dir(s, from, to);
                }
            }
        }
        // Each name the call gave, as it stands now, applied to its
        // directory's kept names -- every name of the call before any
        // directory's names are recorded, so that a rename within one
        // directory is recorded as one change.
        let mut parents: Vec<(usize, PathBuf)> = Vec::new();
        for (sid, p) in &hit {
            let (Some(parent), Some(name)) = (p.parent(), p.file_name()) else {
                continue;
            };
            let entry = std::fs::symlink_metadata(p).ok().map(|m| Entry {
                id: id_of(p).unwrap_or((std::os::unix::fs::MetadataExt::ino(&m), 0, 0)),
                dir: m.is_dir(),
            });
            if let Some(s) = st.sessions.get_mut(*sid).and_then(|s| s.as_mut()) {
                let l = s.dirs.entry(parent.to_path_buf()).or_default();
                match l.now.as_mut() {
                    None => l.now = Some(list(parent)),
                    Some(kept) => match entry {
                        Some(e) => {
                            kept.insert(name.to_os_string(), e);
                        }
                        None => {
                            kept.remove(name);
                        }
                    },
                }
            }
            if !parents.contains(&(*sid, parent.to_path_buf())) {
                parents.push((*sid, parent.to_path_buf()));
            }
        }
        for (sid, parent) in &parents {
            if let Some(s) = st.sessions.get_mut(*sid).and_then(|s| s.as_mut()) {
                s.tick += 1;
                let t = s.tick;
                let l = s.dirs.entry(parent.clone()).or_default();
                let names = l.now.clone().unwrap_or_default();
                if l.since.last().map(|(_, x)| x) != Some(&names) {
                    l.since.push((t, names));
                }
            }
        }
        // A name change whose directory entry's writeback the session's
        // rule fails (`WbFault`): recorded on the directory, told once to
        // each description of it open now, as a file's is.
        for (sid, p) in &hit {
            if let Some(s) = st.sessions.get_mut(*sid).and_then(|s| s.as_mut()) {
                dir_writeback_failed(s, p, what);
            }
        }
        for sid in &sids {
            if let Some(s) = st.sessions.get_mut(*sid).and_then(|s| s.as_mut()) {
                s.naming -= 1;
            }
        }
    });
    // SAFETY: as above.
    unsafe { *libc::__errno_location() = errno };
    r
}

/// A directory renamed: what its syncs covered, of it and of every
/// directory below it, is known by its new path.
fn move_dir(s: &mut Sess, from: &Path, to: &Path) {
    // `join` of an empty rest leaves a slash, which `components` drops.
    let moved = |p: &Path| p.strip_prefix(from).ok().map(|rest| to.join(rest));
    let under: Vec<PathBuf> = s
        .dirs
        .keys()
        .filter(|p| p.starts_with(from))
        .cloned()
        .collect();
    if under.is_empty() {
        return;
    }
    s.dirs.retain(|p, _| !p.starts_with(to));
    s.ticks
        .retain(|k, _| !matches!(k, Key::Dir(p) if p.starts_with(to)));
    for p in under {
        let new: PathBuf = moved(&p).unwrap_or_default().components().collect();
        if let Some(l) = s.dirs.remove(&p) {
            s.dirs.insert(new.clone(), l);
        }
        if let Some(t) = s.ticks.remove(&Key::Dir(p)) {
            s.ticks.insert(Key::Dir(new), t);
        }
    }
}

/// # Safety
/// libc's `close`. Where a writeback error is recorded on the file and this
/// is its last description, the record goes with it (`WbFault`, line 4). What
/// the descriptor was owed goes with it wherever anything is watched, or to
/// a descriptor left of the same description, a `dup` made since: the
/// next file opened is given its number, and is owed nothing. A failure that
/// comes while the close is on its way owes the descriptor and not its
/// number (`Desc`).
#[no_mangle]
pub unsafe extern "C" fn close(fd: c_int) -> c_int {
    let mut seam = None;
    if ACTIVE.load(Ordering::Acquire) != 0 {
        enter(|| {
            let mut st = state();
            let me = desc(fd);
            let owed = |s: &Sess| {
                s.owed.iter().any(|&(o, _, _)| o == me)
                    || s.wb.values().any(|r| r.open_at.contains(&me))
            };
            let dup = if st.sessions.iter().flatten().any(owed) {
                let mut same = open_that(|o| o != fd && same_description(o, fd));
                same.pop()
            } else {
                None
            };
            for s in st.sessions.iter_mut().flatten() {
                for at in 0..s.owed.len() {
                    if let ((o, id, e), Some(d)) = (s.owed[at], dup) {
                        if o == me && !s.owed.iter().any(|&(o, x, _)| o == d && x == id) {
                            s.owed.push((d, id, e));
                        }
                    }
                }
                s.owed.retain(|&(o, _, _)| o != me);
                for r in s.wb.values_mut() {
                    if r.open_at.contains(&me) {
                        r.open_at.extend(dup);
                    }
                    r.open_at.retain(|&o| o != me);
                }
            }
            if st.sessions.iter().flatten().any(|s| s.closing.is_some()) {
                seam = fd_path(fd).and_then(|p| {
                    let s = st.sessions.get(session_of(&st, &p)?)?.as_ref()?;
                    Some((s.closing.clone()?, p))
                });
            }
        });
    }
    if WB_LIVE.load(Ordering::Acquire) != 0 {
        enter(|| {
            let id = id_of_fd(fd)?;
            let p = fd_path(fd)?;
            let mut st = state();
            let sid = session_of(&st, &p)?;
            let s = st.sessions.get_mut(sid).and_then(|s| s.as_mut())?;
            if !s.wb.contains_key(&id) {
                return Some(());
            }
            if !open_on(id).iter().any(|o| o.fd != fd) {
                s.wb.remove(&id);
                s.owed.retain(|&(_, x, _)| x != id);
                WB_LIVE.fetch_sub(1, Ordering::AcqRel);
                s.trail.push(format!(
                    "   (the last description of {} closed: its writeback error is dropped with it)",
                    p.display()
                ));
            }
            Some(())
        });
    }
    if let Some((h, p)) = seam {
        h("close", &p);
    }
    if ACTIVE.load(Ordering::Acquire) == 0 {
        // SAFETY: the call's own argument.
        return ret_int(unsafe { close_for_real(fd) });
    }
    let mut closes = closes();
    *closes.entry(fd).or_insert(0) += 1;
    // SAFETY: the call's own argument.
    ret_int(unsafe { close_for_real(fd) })
}

#[cfg(not(supdb_tsan))]
unsafe fn close_for_real(fd: c_int) -> libc::c_long {
    // SAFETY: the call's own argument.
    unsafe { libc::syscall(libc::SYS_close, fd) }
}

/// Through the thread sanitizer's own `close`, which this layer's stands in
/// front of: it holds what was done to a descriptor by its number until the
/// number is closed, and one closed behind its back and given out again is a
/// race to it.
#[cfg(supdb_tsan)]
unsafe fn close_for_real(fd: c_int) -> libc::c_long {
    extern "C" {
        fn __interceptor_close(fd: c_int) -> c_int;
    }
    // SAFETY: as `close`, which it is.
    libc::c_long::from(unsafe { __interceptor_close(fd) })
}

fn ret_int(r: c_long) -> c_int {
    r as c_int
}

// The definitions the static link binds the binary's calls to. Each makes
// its call through `syscall`, which sets `errno` as the libc function
// would.

/// # Safety
/// libc's `fsync`.
#[no_mangle]
pub unsafe extern "C" fn fsync(fd: c_int) -> c_int {
    // SAFETY: the system call of the function's own contract.
    ret_int(on_sync(fd, "fsync", || unsafe {
        libc::syscall(libc::SYS_fsync, fd)
    }))
}

/// # Safety
/// libc's `fdatasync`.
#[no_mangle]
pub unsafe extern "C" fn fdatasync(fd: c_int) -> c_int {
    // SAFETY: as `fsync`.
    ret_int(on_sync(fd, "fdatasync", || unsafe {
        libc::syscall(libc::SYS_fdatasync, fd)
    }))
}

/// # Safety
/// libc's `syncfs`: a sync of the directory it is asked through, and of
/// nothing else here, which is less than the call promises.
#[no_mangle]
pub unsafe extern "C" fn syncfs(fd: c_int) -> c_int {
    // SAFETY: as `fsync`.
    ret_int(on_sync(fd, "syncfs", || unsafe {
        libc::syscall(libc::SYS_syncfs, fd)
    }))
}

/// # Safety
/// libc's `sync_file_range`.
#[no_mangle]
pub unsafe extern "C" fn sync_file_range(fd: c_int, at: i64, len: i64, flags: c_uint) -> c_int {
    // SAFETY: as `fsync`.
    ret_int(on_range(fd, flags, || unsafe {
        libc::syscall(libc::SYS_sync_file_range, fd, at, len, flags)
    }))
}

/// # Safety
/// libc's `fstatfs`: a watched file stands on a device, whatever the
/// filesystem the test's directory is on, or on an overlay mount
/// (`Session::overlay`), with the room a test names (`Session::counts`).
#[no_mangle]
pub unsafe extern "C" fn fstatfs(fd: c_int, st: *mut libc::statfs) -> c_int {
    // SAFETY: the system call of the function's own contract.
    let rc = unsafe { libc::syscall(libc::SYS_fstatfs, fd, st) } as c_int;
    if rc == 0 && ACTIVE.load(Ordering::Acquire) != 0 {
        let on = enter(|| {
            let sid = find(&fd_path(fd)?)?;
            let of = |s: &Sess| (s.overlay, s.counts);
            state().sessions.get_mut(sid)?.as_ref().map(of)
        });
        if let Some((overlay, counts)) = on.flatten() {
            let stands_on = if overlay {
                libc::OVERLAYFS_SUPER_MAGIC
            } else {
                libc::EXT4_SUPER_MAGIC
            };
            // SAFETY: the caller's buffer, which the call filled.
            let st = unsafe { &mut *st };
            st.f_type = stands_on;
            if let Some((all, free)) = counts {
                // Counted in blocks of another size than `f_bsize`, as some
                // filesystems count them.
                st.f_frsize = 512;
                (st.f_blocks, st.f_bfree) = (all / 512, free / 512);
            }
        }
    }
    rc
}

/// # Safety
/// libc's `splice`: a write of the file it moves bytes into.
#[no_mangle]
pub unsafe extern "C" fn splice(
    from: c_int,
    from_at: *mut i64,
    to: c_int,
    to_at: *mut i64,
    n: usize,
    flags: c_uint,
) -> isize {
    // SAFETY: as `fsync`.
    on_fd(to, "splice", || unsafe {
        libc::syscall(libc::SYS_splice, from, from_at, to, to_at, n, flags)
    }) as isize
}

/// # Safety
/// libc's `write`.
#[no_mangle]
pub unsafe extern "C" fn write(fd: c_int, buf: *const c_void, n: usize) -> isize {
    // SAFETY: as `fsync`.
    on_fd_over(fd, "write", Some((None, n)), || unsafe {
        libc::syscall(libc::SYS_write, fd, buf, n)
    }) as isize
}

/// The bytes a vectored write names.
///
/// # Safety
/// `iov` is an array of `n` spans.
unsafe fn iov_len(iov: *const libc::iovec, n: c_int) -> usize {
    (0..n.max(0) as usize)
        // SAFETY: within the caller's array.
        .map(|i| unsafe { (*iov.add(i)).iov_len })
        .sum()
}

/// # Safety
/// libc's `writev`.
#[no_mangle]
pub unsafe extern "C" fn writev(fd: c_int, iov: *const libc::iovec, n: c_int) -> isize {
    // SAFETY: the caller's array of `n` spans, by the call's contract.
    let len = unsafe { iov_len(iov, n) };
    // SAFETY: as `fsync`.
    on_fd_over(fd, "writev", Some((None, len)), || unsafe {
        libc::syscall(libc::SYS_writev, fd, iov, n)
    }) as isize
}

/// # Safety
/// libc's `pwrite64`.
#[no_mangle]
pub unsafe extern "C" fn pwrite64(fd: c_int, buf: *const c_void, n: usize, at: i64) -> isize {
    // SAFETY: as `fsync`.
    on_fd_over(fd, "pwrite", Some((Some(at), n)), || unsafe {
        libc::syscall(libc::SYS_pwrite64, fd, buf, n, at)
    }) as isize
}

/// The pages a write of `n` bytes at `at` just went over, or one that ended
/// where the descriptor stands: dirty again where a failed sync lost them.
fn written_again(fd: c_int, at: Option<i64>, n: usize) {
    // SAFETY: a call that moves nothing and takes no pointer.
    let stands = || unsafe { libc::syscall(libc::SYS_lseek, fd, 0, libc::SEEK_CUR) };
    let at = at.unwrap_or_else(|| stands() - n as c_long).max(0) as usize;
    dirty_again(fd, at..at + n);
}

/// The pages of a span of `fd`'s file a failed sync lost, dirty again
/// whatever bytes they hold: the next sync covers them.
fn dirty_again(fd: c_int, span: std::ops::Range<usize>) {
    let (Some(p), Some(id)) = (fd_path(fd), id_of_fd(fd)) else {
        return;
    };
    let mut st = state();
    let Some(sid) = session_of(&st, &p) else {
        return;
    };
    let Some(s) = st.sessions.get_mut(sid).and_then(|s| s.as_mut()) else {
        return;
    };
    if let Some((synced, lost)) = s.lossy.get_mut(&id) {
        let from = span.start / 4096 * 4096;
        let to = span.end.next_multiple_of(4096).min(lost.len());
        if from < to {
            if synced.len() < to {
                synced.resize(to, 0);
            }
            for i in (from..to).step_by(4096) {
                let page = i..(i + 4096).min(to);
                if !(s.keeps && synced[page.clone()].iter().all(|&b| b == 0)) {
                    synced[page.clone()].copy_from_slice(&lost[page]);
                }
            }
        }
    }
}

/// # Safety
/// libc's `posix_fadvise`: an ask for a file's pages (`DONTNEED`) is a step,
/// and gives a file a failed sync lost pages of the device's bytes there, of
/// the whole pages of the range.
#[no_mangle]
pub unsafe extern "C" fn posix_fadvise(fd: c_int, at: i64, len: i64, advice: c_int) -> c_int {
    // SAFETY: the system call of the function's own contract.
    let real = || unsafe { libc::syscall(libc::SYS_fadvise64, fd, at, len, advice) } as c_int;
    let real = || if real() == 0 { 0 } else { libc::EINVAL };
    if advice != libc::POSIX_FADV_DONTNEED || ACTIVE.load(Ordering::Acquire) == 0 {
        return real();
    }
    let asked = enter(|| {
        let (p, id) = (fd_path(fd)?, id_of_fd(fd)?);
        let sid = find(&p)?;
        step(sid, &format!("dropped({at},{len})"), &p);
        let mut st = state();
        let s = st.sessions.get_mut(sid).and_then(|s| s.as_mut())?;
        if s.keeps {
            return Some(Asked::Kept);
        }
        let name = p.file_name().unwrap_or_default().to_string_lossy();
        let mut asked = Asked::Kernel;
        if let Some((_, came)) = s.keeps_once.as_mut().filter(|(n, _)| name.starts_with(n)) {
            if !std::mem::replace(came, true) {
                return Some(Asked::Kept);
            }
            asked = Asked::All;
        }
        if let Some((synced, lost)) = s.lossy.get_mut(&id) {
            let now = own_read_fd("an ask for its pages", fd);
            let device = past_loss(synced, lost, now.clone(), false);
            // The lost pages of the range alone, each where it lies: another
            // thread may be writing the file's others, or have it mapped.
            let f = std::fs::OpenOptions::new()
                .write(true)
                .open(format!("/proc/self/fd/{fd}"))
                .expect("cutfs: the file opened to lay the device's bytes back");
            let end = if len == 0 { i64::MAX } else { at + len };
            for i in (0..now.len()).step_by(4096) {
                let page = i..(i + 4096).min(now.len());
                let asked = i as i64 >= at && page.end as i64 <= end.max(at);
                if asked && device[page.clone()] != now[page.clone()] {
                    std::os::unix::fs::FileExt::write_all_at(&f, &device[page.clone()], i as u64)
                        .expect("cutfs: the device's bytes laid back");
                    // Nothing of it is in the cache alone from here.
                    if lost.len() < page.end {
                        lost.resize(page.end, 0);
                    }
                    lost[page.clone()].copy_from_slice(&device[page]);
                }
            }
        }
        Some(asked)
    });
    match asked.flatten() {
        Some(Asked::Kept) => 0,
        Some(Asked::All) => {
            let asked = Instant::now();
            loop {
                let rc = real();
                if rc != 0 || !cached(fd, at, len) {
                    return rc;
                }
                assert!(
                    asked.elapsed() < Duration::from_secs(20),
                    "the pages of a file stay"
                );
                std::thread::yield_now();
            }
        }
        _ => real(),
    }
}

/// What an ask for a file's pages gives back: none, what the kernel does, or
/// all, the ask made until they are gone.
enum Asked {
    Kept,
    Kernel,
    All,
}

/// Whether a page the kernel gives back for `[at, at + len)` of `fd` is in the
/// cache: the whole ones of the range and the file's last, a length of nothing
/// reaching its end. By `mincore` over a mapping nothing reads.
fn cached(fd: c_int, at: i64, len: i64) -> bool {
    // SAFETY: plain integers, for which zeroes are a value; `fd` is open for
    // the length of the call that asks, and the mapping is this function's.
    unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        assert_eq!(libc::fstat(fd, &mut st), 0);
        let page = libc::sysconf(libc::_SC_PAGESIZE);
        let to = match at + len {
            _ if len == 0 => st.st_size,
            end if end == st.st_size => end,
            end => st.st_size.min(end / page * page),
        };
        let from = (at + page - 1) / page * page;
        if to <= from {
            return false;
        }
        let n = (to - from) as usize;
        let m = libc::mmap(
            std::ptr::null_mut(),
            n,
            libc::PROT_READ,
            libc::MAP_SHARED,
            fd,
            from,
        );
        assert_ne!(m, libc::MAP_FAILED);
        let mut v = vec![0u8; n.div_ceil(page as usize)];
        let rc = libc::mincore(m, n, v.as_mut_ptr().cast());
        libc::munmap(m, n);
        assert_eq!(rc, 0);
        v.iter().any(|b| b & 1 != 0)
    }
}

/// How much of the file `fd` a copy of at most `n` bytes from `at`, or from
/// where the descriptor stands, reads: what it writes of the other.
fn copies(fd: c_int, at: Option<i64>, n: usize) -> usize {
    let len = std::fs::metadata(format!("/proc/self/fd/{fd}")).map_or(0, |m| m.len());
    n.min(len.saturating_sub(write_at(fd, at, len)) as usize)
}

/// # Safety
/// libc's `copy_file_range`: a write of the file it copies into.
#[no_mangle]
pub unsafe extern "C" fn copy_file_range(
    fd_in: c_int,
    off_in: *mut i64,
    fd_out: c_int,
    off_out: *mut i64,
    len: usize,
    flags: u32,
) -> isize {
    // SAFETY: as `fsync`, and where it is given, the caller's offset.
    let at = unsafe { off_out.as_ref() }.copied();
    // SAFETY: as above, of the file it reads.
    let n = copies(fd_in, unsafe { off_in.as_ref() }.copied(), len);
    // SAFETY: as `fsync`.
    on_fd_over(fd_out, "copy_file_range", Some((at, n)), || unsafe {
        libc::syscall(
            libc::SYS_copy_file_range,
            fd_in,
            off_in,
            fd_out,
            off_out,
            len,
            flags,
        )
    }) as isize
}

/// # Safety
/// libc's `sendfile64`: a write of the file it sends into.
#[no_mangle]
pub unsafe extern "C" fn sendfile64(out_fd: c_int, in_fd: c_int, off: *mut i64, n: usize) -> isize {
    // SAFETY: the caller's offset, by the call's contract.
    let n = copies(in_fd, unsafe { off.as_ref() }.copied(), n);
    // SAFETY: as `fsync`.
    on_fd_over(out_fd, "sendfile", Some((None, n)), || unsafe {
        libc::syscall(libc::SYS_sendfile, out_fd, in_fd, off, n)
    }) as isize
}

/// # Safety
/// libc's `pwritev`, whose offset a 64-bit kernel takes whole in the low
/// word.
#[no_mangle]
pub unsafe extern "C" fn pwritev(fd: c_int, iov: *const libc::iovec, n: c_int, at: i64) -> isize {
    // SAFETY: the caller's array of `n` spans, by the call's contract.
    let len = unsafe { iov_len(iov, n) };
    // SAFETY: as `fsync`.
    on_fd_over(fd, "pwritev", Some((Some(at), len)), || unsafe {
        libc::syscall(libc::SYS_pwritev, fd, iov, n, at, 0)
    }) as isize
}

/// # Safety
/// libc's `ftruncate64`.
#[no_mangle]
pub unsafe extern "C" fn ftruncate64(fd: c_int, len: i64) -> c_int {
    // SAFETY: as `fsync`.
    let r = ret_int(on_fd(fd, "ftruncate", || {
        let was = enter(|| std::fs::metadata(format!("/proc/self/fd/{fd}")).map_or(0, |m| m.len()));
        // SAFETY: as `fsync`.
        let r = unsafe { libc::syscall(libc::SYS_ftruncate, fd, len) };
        // A cut zeroes the end of the page it falls in and drops the pages
        // past it.
        if r == 0 && was.is_some_and(|was| (len as u64) < was) {
            enter(|| dirty_again(fd, len as usize..was.unwrap_or(0) as usize));
        }
        r
    }));
    if r == 0 && len == 0 {
        emptied(fd);
    }
    r
}

/// # Safety
/// libc's `fallocate`, the call "zero_range" where that is what it asks. A
/// range zeroed is of blocks the file has as if none had been written,
/// whatever a failed sync left of its pages.
#[no_mangle]
pub unsafe extern "C" fn fallocate(fd: c_int, mode: c_int, at: i64, len: i64) -> c_int {
    let zeroes = mode & libc::FALLOC_FL_ZERO_RANGE != 0;
    let what = if zeroes { "zero_range" } else { "fallocate" };
    if mode & libc::FALLOC_FL_KEEP_SIZE == 0 {
        WRITE.set(Some((fd, Some(at), len as usize)));
    }
    // SAFETY: as `fsync`.
    let r = ret_int(on_fd(fd, what, || unsafe {
        libc::syscall(libc::SYS_fallocate, fd, mode, at, len)
    }));
    WRITE.set(None);
    if r == 0 && zeroes && ACTIVE.load(Ordering::Acquire) != 0 {
        enter(|| {
            let id = id_of_fd(fd)?;
            for s in state().sessions.iter_mut().flatten() {
                if let Some((synced, lost)) = s.lossy.get_mut(&id) {
                    let end = ((at + len) as usize).min(lost.len());
                    if synced.len() < end {
                        synced.resize(end, 0);
                    }
                    let zeroed = (at as usize).min(end)..end;
                    lost[zeroed.clone()].copy_from_slice(&synced[zeroed]);
                }
            }
            Some(())
        });
    }
    r
}

/// # Safety
/// libc's `rename`.
#[no_mangle]
pub unsafe extern "C" fn rename(from: *const c_char, to: *const c_char) -> c_int {
    let paths = if ACTIVE.load(Ordering::Acquire) == 0 {
        vec![]
    } else {
        enter(|| vec![resolve(libc::AT_FDCWD, from), resolve(libc::AT_FDCWD, to)])
            .unwrap_or_default()
    };
    // SAFETY: as `fsync`.
    ret_int(on_names("rename", &paths, || unsafe {
        libc::syscall(libc::SYS_renameat, libc::AT_FDCWD, from, libc::AT_FDCWD, to)
    }))
}

/// # Safety
/// libc's `unlink`.
#[no_mangle]
pub unsafe extern "C" fn unlink(path: *const c_char) -> c_int {
    let paths = if ACTIVE.load(Ordering::Acquire) == 0 {
        vec![]
    } else {
        enter(|| vec![resolve(libc::AT_FDCWD, path)]).unwrap_or_default()
    };
    // SAFETY: as `fsync`.
    ret_int(on_names("unlink", &paths, || unsafe {
        libc::syscall(libc::SYS_unlinkat, libc::AT_FDCWD, path, 0)
    }))
}

/// # Safety
/// libc's `unlinkat`.
#[no_mangle]
pub unsafe extern "C" fn unlinkat(dirfd: c_int, path: *const c_char, flags: c_int) -> c_int {
    let paths = if ACTIVE.load(Ordering::Acquire) == 0 {
        vec![]
    } else {
        enter(|| vec![resolve(dirfd, path)]).unwrap_or_default()
    };
    // SAFETY: as `fsync`.
    ret_int(on_names("unlinkat", &paths, || unsafe {
        libc::syscall(libc::SYS_unlinkat, dirfd, path, flags)
    }))
}

/// # Safety
/// libc's `linkat`.
#[no_mangle]
pub unsafe extern "C" fn linkat(
    fromfd: c_int,
    from: *const c_char,
    tofd: c_int,
    to: *const c_char,
    flags: c_int,
) -> c_int {
    let paths = if ACTIVE.load(Ordering::Acquire) == 0 {
        vec![]
    } else {
        enter(|| vec![resolve(tofd, to)]).unwrap_or_default()
    };
    // SAFETY: as `fsync`.
    ret_int(on_names("link", &paths, || unsafe {
        libc::syscall(libc::SYS_linkat, fromfd, from, tofd, to, flags)
    }))
}

/// # Safety
/// libc's `flock`.
#[no_mangle]
pub unsafe extern "C" fn flock(fd: c_int, op: c_int) -> c_int {
    if ACTIVE.load(Ordering::Acquire) != 0 {
        let refused = enter(|| {
            let p = fd_path(fd)?;
            let sid = find(&p)?;
            let (end, e) = state().sessions.get(sid)?.as_ref()?.no_lock?;
            p.to_string_lossy().ends_with(end).then_some(e)
        });
        if let Some(e) = refused.flatten() {
            return ret_int(failed(e));
        }
    }
    // SAFETY: the system call of the function's own contract.
    ret_int(unsafe { libc::syscall(libc::SYS_flock, fd, op) })
}

/// # Safety
/// libc's `rmdir`.
#[no_mangle]
pub unsafe extern "C" fn rmdir(path: *const c_char) -> c_int {
    let paths = if ACTIVE.load(Ordering::Acquire) == 0 {
        vec![]
    } else {
        enter(|| vec![resolve(libc::AT_FDCWD, path)]).unwrap_or_default()
    };
    // SAFETY: as `fsync`.
    ret_int(on_names("rmdir", &paths, || unsafe {
        libc::syscall(libc::SYS_unlinkat, libc::AT_FDCWD, path, libc::AT_REMOVEDIR)
    }))
}

/// An open that may create its file: a change of names where `O_CREAT`
/// asks for one, so that a creation is ordered among the renames and the
/// unlinks; a plain open otherwise. The mode is read as a fixed third
/// argument, as the variadic one arrives on the 64-bit Linux ABIs. Std's
/// opens are `open64` and `openat64`; libc's own `open` is left as it is,
/// since a definition of it must be variadic, and the library calls it
/// with no `O_CREAT` (`vault::open`'s descriptor reopen, read-only).
fn on_open(dirfd: c_int, path: *const c_char, flags: c_int, mode: c_uint) -> c_int {
    // SAFETY: the system call of libc's `openat`, with the caller's own
    // arguments.
    let real = || unsafe { libc::syscall(libc::SYS_openat, dirfd, path, flags, mode) };
    if flags & libc::O_CREAT == 0 || ACTIVE.load(Ordering::Acquire) == 0 {
        return real() as c_int;
    }
    let paths = enter(|| vec![resolve(dirfd, path)]).unwrap_or_default();
    let fd = on_names("create", &paths, real) as c_int;
    if fd >= 0 && flags & libc::O_TRUNC != 0 {
        emptied(fd);
    }
    fd
}

/// A file cut to nothing holds none of the pages a failed sync lost: what
/// is written from there goes to blocks of its own, as ext4 has it.
fn emptied(fd: c_int) {
    if ACTIVE.load(Ordering::Acquire) == 0 {
        return;
    }
    enter(|| {
        let id = id_of_fd(fd)?;
        for s in state().sessions.iter_mut().flatten() {
            s.lossy.remove(&id);
        }
        Some(())
    });
}

// libc's `open` is the layer's `open64`: the compiler refuses a definition
// of `open` that is not variadic, which a stable one cannot be, so the
// symbol is made in assembly and jumps there with the caller's arguments
// as they came, which on these ABIs is where a fixed third one is read.
#[cfg(target_arch = "x86_64")]
std::arch::global_asm!(
    ".globl open",
    ".type open, @function",
    "open:",
    "jmp {open64}",
    ".size open, . - open",
    open64 = sym open64,
);
#[cfg(target_arch = "aarch64")]
std::arch::global_asm!(
    ".globl open",
    ".type open, %function",
    "open:",
    "b {open64}",
    ".size open, . - open",
    open64 = sym open64,
);

/// # Safety
/// libc's `open64`.
#[no_mangle]
pub unsafe extern "C" fn open64(path: *const c_char, flags: c_int, mode: c_uint) -> c_int {
    on_open(libc::AT_FDCWD, path, flags, mode)
}

/// # Safety
/// libc's `openat64`.
#[no_mangle]
pub unsafe extern "C" fn openat64(
    dirfd: c_int,
    path: *const c_char,
    flags: c_int,
    mode: c_uint,
) -> c_int {
    on_open(dirfd, path, flags, mode)
}

/// # Safety
/// libc's `mkdir`.
#[no_mangle]
pub unsafe extern "C" fn mkdir(path: *const c_char, mode: c_uint) -> c_int {
    let paths = if ACTIVE.load(Ordering::Acquire) == 0 {
        vec![]
    } else {
        enter(|| vec![resolve(libc::AT_FDCWD, path)]).unwrap_or_default()
    };
    // SAFETY: as `fsync`.
    ret_int(on_names("mkdir", &paths, || unsafe {
        libc::syscall(libc::SYS_mkdirat, libc::AT_FDCWD, path, mode)
    }))
}

/// A watch over directories, ended when it drops.
pub struct Session {
    sid: usize,
    taken: Arc<AtomicBool>,
}

/// Watch `roots`, each a directory that exists: what stands in them now is
/// taken as synced.
pub fn watch(roots: &[&Path]) -> Session {
    let roots: Vec<PathBuf> = roots
        .iter()
        .map(|r| std::fs::canonicalize(r).expect("a watched directory exists"))
        .collect();
    let taken = Arc::new(AtomicBool::new(false));
    let sess = enter(|| {
        let mut s = Sess {
            roots: roots.clone(),
            dirs: HashMap::new(),
            images: HashMap::new(),
            gone: HashMap::new(),
            over: HashMap::new(),
            steps: 0,
            cut_at: None,
            cut: None,
            taken: taken.clone(),
            trail: Vec::new(),
            counted: None,
            skip: None,
            skipped: 0,
            fault: None,
            faults: 0,
            before_ticket: None,
            in_flight: None,
            returned: None,
            before_sync: None,
            overlay: false,
            counts: None,
            writeback: None,
            evict: false,
            evicted: 0,
            wb: HashMap::new(),
            after_sync: None,
            torn: Vec::new(),
            lossy: HashMap::new(),
            keeps: false,
            keeps_once: None,
            no_lock: None,
            inflight: HashMap::new(),
            owed: Vec::new(),
            listed: None,
            closing: None,
            syncs: 0,
            tick: 0,
            ticks: HashMap::new(),
            naming: 0,
            compared: 0,
            differed: Vec::new(),
        };
        baseline(&mut s);
        s
    })
    .expect("not inside the layer");
    let mut st = state();
    for s in st.sessions.iter().flatten() {
        for r in &s.roots {
            assert!(
                !roots.iter().any(|q| q.starts_with(r) || r.starts_with(q)),
                "two sessions watch {}",
                r.display()
            );
        }
    }
    let sid = match st.sessions.iter().position(|s| s.is_none()) {
        Some(i) => {
            st.sessions[i] = Some(sess);
            i
        }
        None => {
            st.sessions.push(Some(sess));
            st.sessions.len() - 1
        }
    };
    ACTIVE.fetch_add(1, Ordering::AcqRel);
    Session { sid, taken }
}

/// Everything in the session's trees taken as synced as it stands.
fn baseline(s: &mut Sess) {
    s.dirs.clear();
    s.images.clear();
    s.gone.clear();
    s.over.clear();
    s.ticks.clear();
    let mut now = BTreeMap::new();
    let mut paths = HashMap::new();
    for r in s.roots.clone() {
        walk(&r, &mut now, &mut paths);
    }
    for (d, l) in now {
        s.dirs.insert(
            d,
            DirLog {
                durable: l.clone(),
                since: Vec::new(),
                now: Some(l),
            },
        );
    }
    for (id, p) in paths {
        if let Some(b) = own_read("the watch's start", &p, true) {
            s.images.insert(id, b);
        }
    }
}

impl Session {
    fn with<R>(&self, f: impl FnOnce(&mut Sess) -> R) -> R {
        let mut st = state();
        f(st.sessions[self.sid].as_mut().expect("the session is open"))
    }

    /// The steps so far.
    pub fn steps(&self) -> u64 {
        self.with(|s| s.steps)
    }

    /// The successful syncs so far, of files and of directories.
    pub fn syncs(&self) -> u64 {
        self.with(|s| s.syncs)
    }

    /// Take the cut before step `n`'s call, `n` past the steps so far.
    pub fn cut_at(&self, n: u64) {
        self.with(|s| {
            assert!(s.cut.is_none(), "a cut is already taken");
            s.cut_at = Some(n);
        });
    }

    /// Take the cut now, where none is taken yet.
    pub fn cut_now(&self) {
        let (n, taken) = self.with(|s| (s.steps, s.cut.is_some()));
        if !taken {
            // Inside the layer, as a step's cut is: the reads the cut makes
            // close what they open, and nothing of the layer is theirs.
            enter(|| take(self.sid, n + 1, "the cut asked for".into()));
        }
    }

    /// Whether the cut has started; a call that returned while this read
    /// false returned before it.
    pub fn taken(&self) -> bool {
        self.taken.load(Ordering::SeqCst)
    }

    /// The flag `taken` reads, for another thread.
    pub fn flag(&self) -> Arc<AtomicBool> {
        self.taken.clone()
    }

    /// Raises, with both, every full listing of a directory that differed
    /// from the names the session kept for it by the calls it binds: a
    /// name changed by a call the layer does not see, or a change it saw
    /// and did not keep. The count of listings held to the kept names.
    pub fn check_names(&self) -> u64 {
        let (compared, differed) = self.with(|s| (s.compared, std::mem::take(&mut s.differed)));
        assert!(
            differed.is_empty(),
            "the layer's names differ from the directory's:\n  {}",
            differed.join("\n  ")
        );
        compared
    }

    /// The names the last restore laid torn, each a file's bytes that are
    /// neither what a sync covered nor everything written to it.
    pub fn torn(&self) -> Vec<String> {
        self.with(|s| s.torn.clone())
    }

    /// The step the cut was taken before and its call.
    pub fn cut_step(&self) -> Option<(u64, String)> {
        self.with(|s| s.cut.as_ref().map(|c| (c.step, c.what.clone())))
    }

    /// The trail of steps kept, oldest first.
    pub fn trail(&self) -> Vec<String> {
        self.with(|s| s.trail.clone())
    }

    /// The trail as it stood when the cut was taken, where one is.
    pub fn cut_trail(&self) -> Option<Vec<String>> {
        self.with(|s| s.cut.as_ref().map(|c| c.trail.clone()))
    }

    /// Only the calls the rule names are steps from here on: a cut is taken
    /// before one of them, whatever calls of other threads of the store fall
    /// between, which stand in the trail behind a `-` and take effect as
    /// every call does. For a test that cuts one operation's own steps.
    pub fn count_only(&self, f: Counted) {
        self.with(|s| s.counted = Some(f));
    }

    /// A rule naming syncs to take as not made, for a control.
    pub fn skip(&self, f: Skip) {
        self.with(|s| s.skip = Some(f));
    }

    /// The session's files as an overlay mount gives them: `fstatfs` names
    /// the filesystem, and a waited `sync_file_range` answers `0` with
    /// nothing written, since the pages are another inode's.
    pub fn overlay(&self) {
        self.with(|s| s.overlay = true);
    }

    /// From here the filesystem of the session's files says that it has `all`
    /// bytes and `free` of them free, whatever is written to it; what the
    /// kernel says of it again at `None`.
    pub fn counts(&self, room: Option<(u64, u64)>) {
        self.with(|s| s.counts = room);
    }

    /// From here an ask for a file's pages gives back none.
    pub fn keep_pages(&self) {
        self.with(|s| s.keeps = true);
    }

    /// The next ask for the pages of a file whose name starts so gives back
    /// none, as one does that finds them dirty, and every ask after it all, as
    /// once they are written: the kernel's flusher may have come before the
    /// first, and may hold a page over the others.
    pub fn keep_pages_once(&self, named: &'static str) {
        self.with(|s| s.keeps_once = Some((named, false)));
    }

    /// From here a `flock` of a file whose path ends in `end` is refused
    /// with `e`, as a filesystem with none refuses it. No step: a lock
    /// changes nothing a cut would lay back.
    pub fn refuse_lock(&self, end: &'static str, e: i32) {
        self.with(|s| s.no_lock = Some((end, e)));
    }

    /// A rule naming calls to fail as a device would.
    pub fn fault(&self, f: Fault) {
        self.with(|s| s.fault = Some(f));
    }

    /// A seam every sync in the session passes before its ticket
    /// (`Hook`).
    pub fn before_ticket(&self, h: Hook) {
        self.with(|s| s.before_ticket = Some(h));
    }

    /// Calls `h` where a sync of a file has failed and the descriptors open
    /// on it are listed, before what each is owed is written, under the
    /// layer's lock: what `h` closes and opens goes by the kernel's calls
    /// and the layer's count of closes alone, as the layer's own files do.
    pub fn listed(&self, h: Hook) {
        self.with(|s| s.listed = Some(h));
    }

    /// Calls `h` with each close of a file, outside the layer's lock, what
    /// its descriptor was owed dropped and the kernel not yet asked.
    pub fn closing(&self, h: Hook) {
        self.with(|s| s.closing = Some(h));
    }

    /// Calls `h` with each sync of a file in flight, outside the layer's
    /// lock: its ticket is taken and what it covers is read, and its call
    /// is not yet made. A test holds one thread's sync there while another
    /// description's call on the same file is made and failed: the sync
    /// began before the failure, is owed nothing of it, and covers what it
    /// read.
    pub fn in_flight(&self, h: Hook) {
        self.with(|s| s.in_flight = Some(h));
    }

    /// Calls `h` with each sync of a file whose call has answered `0`,
    /// outside the layer's lock, before the layer records what the sync
    /// covered. A test holds a sync there while another description's sync
    /// of the file fails: the held sync has answered, and what it read is
    /// on the device.
    pub fn returned(&self, h: Hook) {
        self.with(|s| s.returned = Some(h));
    }

    /// Calls `h` with each sync's call and path as it begins, outside the
    /// layer's lock and before its step is counted or its fault asked: a
    /// test may hold one thread's sync there while another thread's call is
    /// made and failed, and may hold the failing call there until the first
    /// is held, each by a count of its own.
    pub fn before_sync(&self, h: Hook) {
        self.with(|s| s.before_sync = Some(h));
    }

    /// Calls `h` with each sync's call, path and answer once the layer has
    /// given it, before the call returns to its caller, outside the
    /// layer's lock (`AfterHook`).
    pub fn after_sync(&self, h: AfterHook) {
        self.with(|s| s.after_sync = Some(h));
    }

    /// A rule naming writes whose writeback fails (`WbFault`).
    pub fn fail_writeback(&self, f: WbFault) {
        self.with(|s| s.writeback = Some(f));
    }

    /// From here the pages a failed sync or writeback loses leave memory
    /// at the failure, and a read through any mapping or description of
    /// the file has what the device holds; so do, at the call, those lost
    /// before it. Linux marks such a page clean and may take it back at any
    /// moment after: a test chooses the moment.
    pub fn evict_lost(&self) {
        enter(|| {
            self.with(|s| {
                s.evict = true;
                for p in s.roots.iter().flat_map(|r| list_files(r)) {
                    let Some(id) = id_of(&p) else { continue };
                    let Some((synced, at)) = s.lossy.get(&id) else {
                        continue;
                    };
                    let now = own_read("the pages lost", &p, false).unwrap_or_default();
                    s.evicted += u64::from(lay_lost(&p, synced, at, &now));
                }
            });
        });
    }

    /// The failures whose lost pages left memory (`evict_lost`).
    pub fn evicted(&self) -> u64 {
        self.with(|s| s.evicted)
    }

    /// The calls the rule failed.
    pub fn faults(&self) -> u64 {
        self.with(|s| s.faults)
    }

    /// The pages of the watched directories' files that read otherwise than
    /// the device holds them, for a sync or a writeback that failed: each
    /// file's name and the page's place in it. A file a live store retires
    /// behind the listing is passed over.
    pub fn lost_and_read(&self) -> Vec<(String, u64)> {
        self.lost_and_read_past(|| {})
    }

    /// `lost_and_read`, with `listed` called between the listing and the
    /// first file's open.
    pub fn lost_and_read_past(&self, listed: impl FnOnce()) -> Vec<(String, u64)> {
        let roots = self.with(|s| s.roots.clone());
        let mut found = Vec::new();
        let files: Vec<PathBuf> = roots
            .iter()
            .flat_map(|r| std::fs::read_dir(r).unwrap())
            .map(|p| p.unwrap().path())
            .collect();
        listed();
        for p in files {
            // One open for the file's identity and its bytes, so that both
            // are of one file whatever the name comes to name.
            let mut f = match std::fs::File::open(&p) {
                Ok(f) => f,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => panic!("{}: {e}", p.display()),
            };
            let Some(id) = id_of_fd(f.as_raw_fd()) else {
                continue;
            };
            let Some((synced, lost)) = self.with(|s| s.lossy.get(&id).cloned()) else {
                continue;
            };
            let mut now = Vec::new();
            std::io::Read::read_to_end(&mut f, &mut now).unwrap();
            let device = past_loss(&synced, &lost, now.clone(), false);
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            found.extend(
                (0..now.len())
                    .step_by(4096)
                    .filter(|&i| {
                        let page = i..(i + 4096).min(now.len());
                        now[page.clone()] != device[page]
                    })
                    .map(|i| (name.clone(), i as u64)),
            );
        }
        found
    }

    /// The syncs the rule took as not made.
    pub fn skipped(&self) -> u64 {
        self.with(|s| s.skipped)
    }

    /// The cut's state under `mode` written into `to`, an empty directory
    /// in no watched tree, as the session's one root would hold it: the
    /// watched tree is left as it stands, and whoever holds it open goes
    /// on. Without a cut taken, one is taken first; it is spent here.
    pub fn restore_into(&self, mode: Mode, to: &Path) {
        self.cut_now();
        self.check_names();
        let (cut, root) = self.with(|s| {
            assert_eq!(s.roots.len(), 1, "one root to lay");
            (s.cut.take().expect("a cut was taken"), s.roots[0].clone())
        });
        let mut rng = mode.draws();
        enter(|| {
            lay_at(
                &cut,
                &root,
                to,
                (&mut rng, mode.tears_slot()),
                &mut HashMap::new(),
                &mut Vec::new(),
            )
        })
        .expect("not inside the layer");
    }

    /// Write what stood at the cut into the watched directory, a flat one
    /// whose store is gone, as the death of the process alone leaves it:
    /// every write made is there, and what no sync covered is covered by
    /// none still, so a cut after it loses that as the first would have.
    /// The descriptors died with the process, and the session goes on from
    /// there with no cut.
    pub fn kill(&self) {
        self.cut_now();
        self.check_names();
        enter(|| {
            let mut st = state();
            let s = st.sessions[self.sid].as_mut().expect("the session is open");
            assert_eq!(s.roots.len(), 1, "one root to lay");
            assert!(s.lossy.is_empty() && s.wb.is_empty(), "no failure to carry");
            let root = s.roots[0].clone();
            let cut = s.cut.take().expect("a cut was taken");
            let states = cut.dirs.get(&root).expect("the root was read").clone();
            assert!(
                states.iter().all(|l| l.values().all(|e| !e.dir)),
                "a flat directory"
            );
            clear(&root);
            let mut done: HashMap<Id, PathBuf> = HashMap::new();
            let mut ids: HashMap<Id, Id> = HashMap::new();
            for (name, e) in states.last().expect("a state stands") {
                let p = root.join(name);
                if let Some(first) = done.get(&e.id) {
                    std::fs::hard_link(first, &p).expect("a link made");
                    continue;
                }
                let present = cut.data[&e.id].1.as_ref().expect("a named file was read");
                std::fs::write(&p, present).expect("a file written");
                ids.insert(e.id, id_of(&p).expect("a file just written"));
                done.insert(e.id, p);
            }
            baseline(s);
            // The files as the cut knew them, each under the identity it was
            // laid with; one no name reached at the cut keeps its own.
            for (id, (synced, present)) in cut.data {
                match ids.get(&id) {
                    Some(&new) => {
                        s.images.insert(new, synced);
                        if let Some(over) = cut.over.get(&id) {
                            s.over.insert(new, over.clone());
                        }
                    }
                    None => {
                        s.images.insert(id, synced);
                        s.gone.extend(present.map(|b| (id, b)));
                        if let Some(over) = cut.over.get(&id) {
                            s.over.insert(id, over.clone());
                        }
                    }
                }
            }
            let mut states: Vec<Listing> = states;
            for e in states.iter_mut().flat_map(|l| l.values_mut()) {
                e.id = ids.get(&e.id).copied().unwrap_or(e.id);
            }
            let tick = s.tick;
            let d = s.dirs.get_mut(&root).expect("the root was read");
            d.durable = states.remove(0);
            d.since = states.into_iter().map(|l| (tick, l)).collect();
            s.torn.clear();
            s.inflight.clear();
            s.owed.clear();
            s.fault = None;
            s.steps = 0;
            s.cut_at = None;
            s.trail.clear();
            self.taken.store(false, Ordering::SeqCst);
        })
        .expect("not inside the layer")
    }

    /// Write the cut's state under `mode` into the watched trees, which
    /// nothing else may touch meanwhile (the store that wrote them is
    /// gone), and take it as synced: the session goes on from there with
    /// no cut. Without a cut taken, one is taken first. The names of the
    /// watched directories the cut found and the state laid lacks.
    pub fn restore(&self, mode: Mode) -> Vec<String> {
        self.cut_now();
        self.check_names();
        enter(|| {
            let mut st = state();
            let s = st.sessions[self.sid].as_mut().expect("the session is open");
            let cut = s.cut.take().expect("a cut was taken");
            let mut rng = mode.draws();
            let mut lost = Vec::new();
            let mut torn = Vec::new();
            for r in s.roots.clone() {
                clear(&r);
                let mut done: HashMap<Id, PathBuf> = HashMap::new();
                let draws = (&mut rng, mode.tears_slot());
                lay_at(&cut, &r, &r, draws, &mut done, &mut torn);
                // The names the cut found that the laid state lacks.
                if let Some(present) = cut.dirs.get(&r).and_then(|v| v.last()) {
                    let laid = list(&r);
                    lost.extend(
                        present
                            .keys()
                            .filter(|n| !laid.contains_key(*n))
                            .map(|n| n.to_string_lossy().into_owned()),
                    );
                }
            }
            baseline(s);
            s.torn = torn;
            s.lossy.clear();
            s.inflight.clear();
            s.owed.clear();
            WB_LIVE.fetch_sub(s.wb.len(), Ordering::AcqRel);
            s.wb.clear();
            s.fault = None;
            s.steps = 0;
            s.cut_at = None;
            s.trail.clear();
            self.taken.store(false, Ordering::SeqCst);
            lost
        })
        .expect("not inside the layer")
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let gone = {
            let mut st = state();
            let gone = st.sessions[self.sid].take();
            if let Some(s) = &gone {
                WB_LIVE.fetch_sub(s.wb.len(), Ordering::AcqRel);
            }
            ACTIVE.fetch_sub(1, Ordering::AcqRel);
            gone
        };
        // Its hooks let go outside the layer's lock: one may hold a
        // store's last reader, whose files close through the layer.
        let differed = gone.map(|s| s.differed).unwrap_or_default();
        // What no restore raised since: raised here, once the session is
        // gone, unless the test is failing already.
        if !std::thread::panicking() {
            assert!(
                differed.is_empty(),
                "the layer's names differ from the directory's:\n  {}",
                differed.join("\n  ")
            );
        }
    }
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn clear(d: &Path) {
    for e in std::fs::read_dir(d)
        .expect("a watched directory reads")
        .flatten()
    {
        let p = e.path();
        if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            std::fs::remove_dir_all(&p).expect("a directory removed");
        } else {
            std::fs::remove_file(&p).expect("a file removed");
        }
    }
}

/// The state of the watched directory `d` laid at `to`, by the draws of a
/// tear and whether it tears a slot (`Mode::TearSlot`).
fn lay_at(
    cut: &Cut,
    d: &Path,
    to: &Path,
    (rng, slot): (&mut Option<Rng>, bool),
    done: &mut HashMap<Id, PathBuf>,
    torn: &mut Vec<String>,
) {
    let Some(states) = cut.dirs.get(d) else {
        return;
    };
    let l = match rng {
        None => &states[0],
        Some(r) => &states[r.below(states.len())],
    };
    for (name, e) in l {
        let p = to.join(name);
        if e.dir {
            std::fs::create_dir(&p).expect("a directory made");
            let stood = cut.at.get(&e.id).cloned();
            lay_at(
                cut,
                &stood.unwrap_or_else(|| d.join(name)),
                &p,
                (rng, slot),
                done,
                torn,
            );
            continue;
        }
        if let Some(first) = done.get(&e.id) {
            std::fs::hard_link(first, &p).expect("a link made");
            continue;
        }
        let (synced, present) = cut.data.get(&e.id).cloned().unwrap_or_default();
        let bytes = match (rng.as_mut(), present) {
            (Some(r), Some(present)) if present != synced => {
                let none = Overs::new();
                let over = cut.over.get(&e.id).unwrap_or(&none);
                let mut b = tear(&synced, &present, over, r);
                let whole = |b: &[u8]| b == synced || b == present;
                if slot && (name == "manifest" || name == "manifest.alt") {
                    for _ in 1..SLOT_DRAWS {
                        if !whole(&b) {
                            break;
                        }
                        b = tear(&synced, &present, over, r);
                    }
                }
                if !whole(&b) {
                    torn.push(name.to_string_lossy().into_owned());
                }
                b
            }
            _ => synced,
        };
        std::fs::write(&p, &bytes).expect("a file written");
        done.insert(e.id, p);
    }
}

const SECTOR: usize = 512;

const PAGE: usize = 4096;

/// What of a file's sectors that differ from their synced bytes a tear
/// gives as they stand: a device writes files and extents, and a file it
/// took whole beside one it took nothing of is a state sectors drawn each
/// on its own never make.
enum Given {
    /// Each sector on its own.
    Sectors,
    /// Each page whole or not, by its number.
    Pages(Vec<bool>),
    /// Those below this one.
    Below(usize),
    /// Every page but this one.
    But(usize),
}

impl Given {
    /// One drawn for a file, half of them by the sector, and whether its
    /// length is the present one, where the pattern says.
    fn drawn(synced: &[u8], present: &[u8], r: &mut Rng) -> (Given, Option<bool>) {
        let to = synced.len().max(present.len());
        let (sectors, pages) = (to.div_ceil(SECTOR), to.div_ceil(PAGE));
        let page = |b: &[u8], p: usize| -> Vec<u8> {
            let from = (p * PAGE).min(b.len());
            b[from..(from + PAGE).min(b.len())].to_vec()
        };
        match r.below(8) {
            0 => {
                let of = (0..pages).map(|_| r.below(2) == 0).collect();
                (Given::Pages(of), None)
            }
            1 => (Given::Below(r.below(sectors + 1)), Some(true)),
            2 => {
                let differ: Vec<usize> = (0..pages)
                    .filter(|&p| page(synced, p) != page(present, p))
                    .collect();
                (Given::But(differ[r.below(differ.len())]), Some(true))
            }
            3 => match r.below(2) == 0 {
                true => (Given::Below(sectors), Some(true)),
                false => (Given::Below(0), Some(false)),
            },
            _ => (Given::Sectors, None),
        }
    }

    fn gives(&self, sector: usize, r: &mut Rng) -> bool {
        match self {
            Given::Sectors => r.below(2) == 0,
            Given::Pages(of) => of[sector / (PAGE / SECTOR)],
            Given::Below(n) => sector < *n,
            Given::But(p) => sector / (PAGE / SECTOR) != *p,
        }
    }
}

/// One state of a file between its synced bytes and its present ones.
fn tear(synced: &[u8], present: &[u8], over: &Overs, r: &mut Rng) -> Vec<u8> {
    let (given, whole) = Given::drawn(synced, present, r);
    let len = match whole.unwrap_or_else(|| r.below(2) == 0) {
        true => present.len(),
        false => synced.len(),
    };
    let mut out = vec![0u8; len];
    let at = |b: &[u8], i: usize| -> Vec<u8> {
        let mut s = vec![0u8; SECTOR];
        if i < b.len() {
            let n = (b.len() - i).min(SECTOR);
            s[..n].copy_from_slice(&b[i..i + n]);
        }
        s
    };
    let mut i = 0;
    while i < len {
        let a = at(synced, i);
        let b = at(present, i);
        let between = over.get(&(i / SECTOR)).map_or(&[][..], |v| v);
        let by_sector = matches!(given, Given::Sectors);
        let pick = if by_sector && !between.is_empty() && r.below(3) == 0 {
            between[r.below(between.len())].1.clone()
        } else if a == b {
            a
        } else if given.gives(i / SECTOR, r) {
            b
        } else {
            // Its synced bytes, which past the synced length are none.
            a
        };
        let n = (len - i).min(SECTOR);
        out[i..i + n].copy_from_slice(&pick[..n]);
        i += SECTOR;
    }
    out
}
