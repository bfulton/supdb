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
//! there and another wrote over, or zeros past the synced length. A file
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
//!   then a read finds what the device holds, and so does one past any cut
//!   since, torn or not. A session may answer that ask and give back none
//!   (`Session::keep_pages`), as a file another process maps does. A lost
//!   page written again, whatever with and by whatever call, is covered by
//!   the next sync: but one whose first write is the one that failed stays
//!   lost, where the cache keeps its pages or the session's files stand on
//!   ext4 (`Session::unwritten_stays`), until it is given back.
//!
//! What failed stays failed past the death of the process (`Session::kill`):
//! the cache reads as it did and the device holds what it held, and the error
//! nobody was told goes with the last description.
//!
//! What it does not model: a write through an open descriptor of a file
//! whose last name has gone, whose bytes are kept as they were then; a
//! sector's bytes between two of its rewrites past the last `KEPT_OVER`;
//! a journal's failed commit, which takes ext4 or
//! xfs read only, and the block layer's own retries. Nor a file's length
//! between two appends since its sync, only the synced one and the present
//! one; nor zeros inside the synced length, which a file cut short and
//! written again can read after a crash. The name of a watched directory in
//! its parent is outside the session and stands through every cut, and a
//! watch is begun over a tree at rest: a name made or removed as it begins
//! is not the layer's to have seen. `tests/kernel.rs` holds the layer's
//! answer beside a kernel's, on a device that fails writes for one call's
//! length (`scripts/kernel.sh`, by hand).
#![allow(dead_code)]

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::{CStr, OsString};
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
    /// The names a failed sync of the directory was for, until each is changed
    /// again (`Session::names_stay_lost`).
    lost: BTreeMap<OsString, LostName>,
}

/// A name a failed sync of its directory was for.
struct LostName {
    /// The session's ticket at the failure.
    at: u64,
    /// What the device has of it.
    device: Option<Entry>,
    /// What stood there at the failure.
    stood: Option<Entry>,
}

impl DirLog {
    /// A sync of the directory failed at the ticket `at`: every name changed
    /// since the last that did not is lost.
    fn lose(&mut self, at: u64) {
        let Some(now) = &self.now else { return };
        for n in self.durable.keys().chain(now.keys()) {
            let (device, stood) = (self.durable.get(n), now.get(n));
            if device != stood {
                self.lost.entry(n.clone()).or_insert_with(|| LostName {
                    at,
                    device: device.cloned(),
                    stood: stood.cloned(),
                });
            }
        }
    }

    /// A sync of the directory has returned `Ok`, which had read `names` at
    /// `ticket`: one that another's failed while it was in flight has lost none
    /// of them, for it would have been told.
    fn covered(&mut self, ticket: u64, names: &Listing) {
        let not =
            |n: &OsString, l: &mut LostName| l.at < ticket || names.get(n) != l.stood.as_ref();
        self.lost.retain(not);
    }

    /// `names`, which a sync of the directory has covered, as the device has them.
    fn on_the_device(&self, mut names: Listing) -> Listing {
        for (n, l) in &self.lost {
            match &l.device {
                Some(e) => names.insert(n.clone(), e.clone()),
                None => names.remove(n),
            };
        }
        names
    }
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
    over: HashMap<Id, Vec<Over>>,
    /// The pages each file had lost (`Lost`), the lengths each had been cut to
    /// since its last sync, and what of each had been written back.
    lossy: Lossy,
    cut_to: HashMap<Id, Shorter>,
    /// The length the device has of each file that is short there
    /// (`Session::lengths_stay`).
    short: HashMap<Id, usize>,
    written: HashMap<Id, Back>,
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
}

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
    open_at: Vec<c_int>,
    told: bool,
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

/// A page of a file whose writeback failed: clean in the cache, which goes on
/// reading what was written to it, and on the device as it was before.
#[derive(Clone)]
struct Lost {
    /// What the device holds of the page, zeroes past the file's synced end.
    device: Vec<u8>,
    /// Written over since, and in no sync or writeback since that: the kernel
    /// gives no such page back.
    dirty: bool,
}

impl Lost {
    /// Whether the write that failed was the page's first, as its being
    /// nothing but zeroes on the device tells: ext4 leaves its block marked
    /// unwritten while the page in the cache counts as mapped, so what is
    /// written over it and synced, each answered `Ok`, reads as zeroes once
    /// the page is given back.
    fn first(&self) -> bool {
        self.device.iter().all(|&b| b == 0)
    }
}

/// A sector as it stood before a write went over it: the session's ticket
/// then, the sector's number and its bytes.
type Over = (u64, usize, Vec<u8>);

/// The lost pages of each file, by number.
type Lossy = HashMap<Id, BTreeMap<usize, Lost>>;

/// The lengths a file has been cut to, in their order, each with the session's
/// ticket then: one that a later cut went as far as is not kept, so that of
/// those since a ticket the first is the least.
type Shorter = Vec<(u64, usize)>;

/// The pages of a file that writebacks put on the device, by number: each with
/// the session's ticket as the last of them read it.
type Back = BTreeMap<usize, (u64, Vec<u8>)>;

const PAGE: usize = 4096;

/// Page `i` of a file's bytes, zeroes past their end.
fn page_of(b: &[u8], i: usize) -> Vec<u8> {
    let mut p = vec![0u8; PAGE];
    if let Some(b) = b.get(i * PAGE..) {
        let n = b.len().min(PAGE);
        p[..n].copy_from_slice(&b[..n]);
    }
    p
}

/// The lines of the lives before kept for `Session::whole_trail`.
const KEPT_PAST: usize = 2000;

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
    over: HashMap<Id, Vec<Over>>,
    steps: u64,
    cut_at: Option<u64>,
    cut: Option<Cut>,
    taken: Arc<AtomicBool>,
    trail: Vec<String>,
    /// The trails of the lives a kill or a restore ended, the last of them
    /// (`KEPT_PAST`).
    past: Vec<String>,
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
    /// The writes whose writeback fails, and the errors recorded on files.
    writeback: Option<WbFault>,
    wb: HashMap<Id, WbRecord>,
    /// Called outside the layer's lock with a sync's answer, before it
    /// returns to its caller (`Session::after_sync`).
    after_sync: Option<AfterHook>,
    /// The names the last restore laid torn: bytes neither what a sync
    /// covered nor all of what was written, relative to their root.
    torn: Vec<String>,
    /// The cuts taken before every step, where a test asked for them, and the
    /// number each is kept with (`Session::cut_each`, `Session::mark`).
    each: Option<Vec<Cutoff>>,
    mark: u64,
    /// The pages each file lost by a failed sync or writeback, by number, and
    /// no write has made dirty since, but for a page that stays lost whatever
    /// is written over it (`Lost::first`).
    lossy: Lossy,
    /// The lengths each file has been cut to since its last sync: what is
    /// written past one lies in blocks of its own.
    cut_to: HashMap<Id, Shorter>,
    /// The length the device has of each file whose last write landed and was
    /// answered with an error (`Session::lengths_stay`).
    short: HashMap<Id, usize>,
    /// What the device has of each file's pages by a waited `sync_file_range`,
    /// or by their being given back, since a sync read them: a page that still
    /// reads so is clean, and no writeback of it can fail. No crash keeps it,
    /// for no flush was asked for.
    written: HashMap<Id, Back>,
    /// Whether an ask for a file's pages gives back none.
    keeps: bool,
    /// Whether a page whose first write failed stays lost, written again or
    /// not, until it is given back (`Session::unwritten_stays`).
    unwritten_stays: bool,
    /// `Session::names_stay_lost`.
    names_stay_lost: bool,
    /// The files whose first ask gives back none and every one after it all,
    /// by the start of a name, and whether the first has come
    /// (`Session::keep_pages_once`).
    keeps_once: Option<(&'static str, bool)>,
    /// The answer to every `flock` of a file whose path ends so
    /// (`Session::refuse_lock`).
    no_lock: Option<(&'static str, i32)>,
    /// The room the file system says it has left, or that it does not say
    /// (`Session::room`).
    room: Option<Option<u64>>,
    /// The bytes each sync in flight read as it began, by file, with its
    /// ticket: a sync that began before a failure covers what it read.
    inflight: HashMap<Id, Vec<(u64, Vec<u8>)>>,
    /// The descriptors open on a file when a sync of it failed through
    /// another, each owed the error at its next sync.
    owed: Vec<(c_int, Id, i32)>,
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

impl Sess {
    /// This life's trail put behind those before it, `how` it ended last.
    fn life_over(&mut self, how: String) {
        self.past.append(&mut self.trail);
        self.past.push(how);
        let old = self.past.len().saturating_sub(KEPT_PAST);
        self.past.drain(..old);
    }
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

/// A step of session `sid`: counted, trailed, and the cut taken first
/// where it falls here.
fn step(sid: usize, what: &str, p: &Path) -> Option<i32> {
    let (cut, fault) = {
        let mut st = state();
        let s = st.sessions.get_mut(sid).and_then(|s| s.as_mut())?;
        let counted = s.counted.as_mut().is_none_or(|f| f(what, p));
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
        if counted && s.each.is_some() {
            let (n, what) = (s.steps, format!("{what} {}", p.display()));
            drop(st);
            take_each(sid, n, what);
        }
        (cut, fault)
    };
    if let Some((n, what)) = cut {
        take(sid, n, what);
    }
    fault
}

/// What the device holds of file `id` once a writeback of all that is dirty
/// has come through, `now` its bytes in the cache: those, but for the pages
/// that are lost.
fn on_the_device(lossy: &Lossy, id: Id, mut now: Vec<u8>) -> Vec<u8> {
    for (&i, l) in lossy.get(&id).into_iter().flatten() {
        if let Some(b) = now.get_mut(i * PAGE..) {
            let n = b.len().min(PAGE);
            b[..n].copy_from_slice(&l.device[..n]);
        }
    }
    now
}

/// What a sync of file `id` that answers `Ok` leaves on the device, `now` its
/// bytes in the cache: what the device then has of them (`on_the_device`), to the
/// length it has.
fn covers(s: &Sess, id: Id, now: Vec<u8>) -> Vec<u8> {
    to_length(&s.short, id, on_the_device(&s.lossy, id, now))
}

/// The bytes the device has of file `id` to the length it has.
fn to_length(short: &HashMap<Id, usize>, id: Id, mut on: Vec<u8>) -> Vec<u8> {
    on.truncate(short.get(&id).copied().unwrap_or(usize::MAX));
    on
}

/// What the device was last given of each page of file `id`, its bytes in the
/// cache `now`: by a sync that answers `Ok` (`covered`), or by a writeback
/// begun after it, which a call that `flushes` does not rest on. None of a page
/// that it was given nothing of since the file was cut short ahead of it.
fn given(s: &Sess, id: Id, now: &[u8], flushes: bool) -> Vec<Option<Vec<u8>>> {
    let (began, mut synced) = covered(s, id);
    let mut cuts = s.cut_to.get(&id).into_iter().flatten();
    if let Some(&(_, len)) = cuts.find(|c| c.0 >= began) {
        synced.truncate(len);
    }
    let back = s.written.get(&id).filter(|_| !flushes);
    let page = |i: usize| match back.and_then(|b| b.get(&i)) {
        Some((t, p)) if *t > began => Some(p.clone()),
        _ => (i * PAGE < synced.len()).then(|| page_of(&synced, i)),
    };
    (0..now.len().div_ceil(PAGE)).map(page).collect()
}

/// The writeback of the pages of file `id` that `fails` takes failed, `now` its
/// bytes in the cache: each that the device was not given as it stands
/// (`given`) is lost, whether an earlier failure lost it or not. How many are.
fn lose_pages(
    s: &mut Sess,
    id: Id,
    now: &[u8],
    flushes: bool,
    fails: &mut dyn FnMut(usize) -> bool,
) -> usize {
    let mut n = 0;
    for (i, given) in given(s, id, now, flushes).into_iter().enumerate() {
        if given.as_ref().is_some_and(|p| *p == page_of(now, i)) || !fails(i) {
            continue;
        }
        let l = Lost {
            device: given.unwrap_or_else(|| vec![0; PAGE]),
            dirty: false,
        };
        s.lossy.entry(id).or_default().insert(i, l);
        n += 1;
    }
    n
}

/// The pages of file `id` that a call which failed had to write are lost: of
/// one that `flushes`, a sync, every page that no sync which answers `Ok` had
/// read, since what was written back before it waits for its flush too, and of
/// any other call each that no waited writeback has written either.
fn lose_all(s: &mut Sess, id: Id, now: &[u8], flushes: bool) {
    lose_pages(s, id, now, flushes, &mut |_| true);
    if flushes {
        s.written.remove(&id);
    }
}

/// The pages of file `id` that are lost and written over since in no writeback
/// under way or done: one has begun.
fn written_out(s: &mut Sess, id: Id) {
    for l in s
        .lossy
        .get_mut(&id)
        .into_iter()
        .flat_map(|l| l.values_mut())
    {
        l.dirty = false;
    }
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
    let cut = cut_of(s, n, what);
    s.cut = Some(cut);
}

/// A cut before step `n` kept beside the others, and the life goes on
/// (`Session::cut_each`).
fn take_each(sid: usize, n: u64, what: String) {
    let _g = GATE.write().unwrap_or_else(|e| e.into_inner());
    let mut st = state();
    let Some(s) = st.sessions.get_mut(sid).and_then(|s| s.as_mut()) else {
        return;
    };
    assert_eq!(s.roots.len(), 1, "one root to lay");
    let cut = Cutoff {
        cut: cut_of(s, n, what),
        root: s.roots[0].clone(),
        mark: s.mark,
    };
    if let Some(each) = &mut s.each {
        each.push(cut);
    }
}

/// Session `s` as a cut before step `n`, the call `what`, finds it.
fn cut_of(s: &mut Sess, n: u64, what: String) -> Cut {
    let mut cut = Cut {
        dirs: BTreeMap::new(),
        data: HashMap::new(),
        over: s.over.clone(),
        lossy: s.lossy.clone(),
        short: s.short.clone(),
        cut_to: s.cut_to.clone(),
        written: s.written.clone(),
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
    cut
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
    on_fd_over(fd, what, None, None, real)
}

/// `on_fd` of a write at `at`, or where the descriptor stands: the sectors
/// its `n` bytes go over are kept first (`Over`), where it says how many.
fn on_fd_over(
    fd: c_int,
    what: &str,
    at: Option<i64>,
    n: Option<usize>,
    real: impl FnOnce() -> c_long,
) -> c_long {
    if ACTIVE.load(Ordering::Acquire) == 0 {
        return real();
    }
    let watched = enter(|| {
        let p = fd_path(fd)?;
        let sid = find(&p)?;
        Some(step(sid, what, &p))
    })
    .flatten();
    match watched {
        Some(Some(e)) => failed(e),
        Some(None) => {
            let _g = GATE.read().unwrap_or_else(|e| e.into_inner());
            let from = enter(|| match at {
                _ if !writes(what) => 0,
                Some(at) => at as u64,
                None => place_of(fd),
            });
            if let (Some(from), Some(n)) = (from, n) {
                enter(|| keep_over(fd, from, n));
            }
            let r = real();
            if r >= 0 && writes(what) {
                // What the call left in `errno`, which the record below
                // would move.
                // SAFETY: this thread's own errno.
                let errno = unsafe { *libc::__errno_location() };
                enter(|| {
                    written_again(fd, from.unwrap_or(0) as usize, r as usize);
                    writeback_failed(fd, what)
                });
                // SAFETY: as above.
                unsafe { *libc::__errno_location() = errno };
            }
            r
        }
        None => real(),
    }
}

/// Where a write through `fd` that names no place lands: the file's end, for a
/// descriptor that appends, or the descriptor's own.
fn place_of(fd: c_int) -> u64 {
    // SAFETY: two calls that move nothing and take no pointer.
    unsafe {
        if libc::fcntl(fd, libc::F_GETFL) & libc::O_APPEND != 0 {
            return std::fs::metadata(format!("/proc/self/fd/{fd}")).map_or(0, |m| m.len());
        }
        libc::syscall(libc::SYS_lseek, fd, 0, libc::SEEK_CUR).max(0) as u64
    }
}

/// The sectors a write of `n` bytes at `at` is about to go over, kept as they
/// stand where the file's last sync did not leave them so.
fn keep_over(fd: c_int, at: u64, n: usize) {
    use std::os::unix::fs::FileExt;
    let Some(id) = id_of_fd(fd) else { return };
    let Ok(f) = std::fs::File::open(format!("/proc/self/fd/{fd}")) else {
        return;
    };
    let len = f.metadata().map_or(0, |m| m.len());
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
        if b == old || kept.iter().any(|o| o.1 == sector && o.2 == b) {
            continue;
        }
        if kept.iter().filter(|o| o.1 == sector).count() >= KEPT_OVER {
            let first = kept.iter().position(|o| o.1 == sector).unwrap();
            kept.remove(first);
        }
        kept.push((t, sector, b));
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
    let open_at: Vec<c_int> = std::fs::read_dir("/proc/self/fd")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<c_int>().ok())
        .filter(|&o| id_of_fd(o) == Some(id))
        .collect();
    for &o in &open_at {
        s.owed.push((o, id, libc::EIO));
    }
    s.trail.push(format!(
        "   (the layer fails the writeback of {} at this {what}: told to the descriptors {open_at:?})",
        dir.display()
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
/// fdatasyncs of its data file in flight across a hundred steps. Ahead of them
/// that sync's ticket, 0 where none has read the file.
fn covered(s: &Sess, id: Id) -> (u64, Vec<u8>) {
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
                (tf, f.clone())
            } else {
                (td, d.clone())
            }
        }
        (Some((t, b)), None) | (None, Some((t, b))) => (t, b.clone()),
        (None, None) => (0, Vec::new()),
    }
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
    let now = own_read_fd(what, fd);
    lose_all(s, id, &now, false);
    record(s, id, what, libc::EIO);
}

/// The writeback of file `id` failed with `e` behind a call that has answered,
/// or with nobody asking, its pages lost (`lose_pages`): every description open
/// on the file is owed the error, or, where none hears it, the first sync
/// through one opened after it (`WbRecord`).
fn record(s: &mut Sess, id: Id, what: &str, e: i32) {
    let open_at: Vec<c_int> = std::fs::read_dir("/proc/self/fd")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<c_int>().ok())
        .filter(|&o| id_of_fd(o) == Some(id))
        .collect();
    for &o in &open_at {
        s.owed.push((o, id, e));
    }
    s.trail.push(format!(
        "   (the layer fails the writeback of this {what}: told to the descriptors {open_at:?})"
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

/// A sync of `fd`, or a waited writeback, which `flushes` nothing, failed with
/// `e`: what it had to write is lost (`lose_all`), and every other description
/// open on the file is owed the error.
fn lose(sid: usize, fd: c_int, e: i32, flushes: bool) {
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
        let others: Vec<c_int> = std::fs::read_dir("/proc/self/fd")
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().to_str()?.parse::<c_int>().ok())
            // Another description, not a duplicate of this one: the
            // kernel reports the error once to a description, and this
            // call is its report to the one `fd` shares with its dups.
            .filter(|&o| o != fd && id_of_fd(o) == Some(id) && !same_description(o, fd))
            .collect();
        let mut st = state();
        if let Some(s) = st.sessions.get_mut(sid).and_then(|s| s.as_mut()) {
            if let (true, true, Some(p)) = (dir, s.names_stay_lost, fd_path(fd)) {
                let at = s.tick;
                s.dirs.entry(p).or_default().lose(at);
            }
            lose_all(s, id, &now, flushes);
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
    if let Some(i) = s
        .owed
        .iter()
        .position(|&(o, x, _)| x == id && (o == fd || same_description(o, fd)))
    {
        let (_, _, e) = s.owed.remove(i);
        // Told once to the description: its dups are told by this report
        // too.
        s.owed
            .retain(|&(o, x, _)| !(x == id && same_description(o, fd)));
        if let Some(r) = s.wb.get_mut(&id) {
            r.told = true;
        }
        s.trail.push(format!(
            "   (this {what} is owed errno {e} by a failed sync of the file)"
        ));
        return Some(e);
    }
    let r = s.wb.get_mut(&id)?;
    if r.told || r.open_at.contains(&fd) {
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
/// writeback error as an `fsync` does: a rule's failure of it loses what is
/// dirty (`lose`) and is its answer, and it answers an error
/// owed this description (`owed_error`). With none it only starts a
/// writeback, a step named `writeback`: Linux answers it before the device
/// has answered anything, so a rule's failure of it is the writeback
/// failing behind it (`record`) -- the call answers `0`. Nothing
/// is recorded as kept either way: the call asks the device for no flush,
/// so it promises nothing a crash keeps. One that writes and waits leaves the
/// pages of `[at, at + len)` clean (`came_through`).
fn on_range(
    fd: c_int,
    (at, len): (i64, i64),
    flags: c_uint,
    real: impl FnOnce() -> c_long,
) -> c_long {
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
    let seen = enter(|| {
        let p = fd_path(fd)?;
        let sid = find(&p)?;
        let fault = step(sid, what, &p);
        Some((sid, fault))
    })
    .flatten();
    let Some((sid, fault)) = seen else {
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
                lose(sid, fd, e, false);
            }
            return failed(e);
        }
        enter(|| {
            let Some(id) = id_of_fd(fd) else { return };
            let mut st = state();
            if let Some(s) = st.sessions.get_mut(sid).and_then(|s| s.as_mut()) {
                let now = own_read_fd(what, fd);
                lose_all(s, id, &now, false);
                record(s, id, what, e);
            }
        });
        return 0;
    }
    enter(|| {
        let id = id_of_fd(fd)?;
        written_out(state().sessions.get_mut(sid)?.as_mut()?, id);
        Some(())
    });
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
    // What the call writes is what stood as it began, as a sync's is.
    let writes = waits && flags & libc::SYNC_FILE_RANGE_WRITE != 0;
    let read = enter(|| {
        let id = id_of_fd(fd).filter(|_| writes)?;
        let mut st = state();
        let s = st.sessions.get_mut(sid)?.as_mut()?;
        s.tick += 1;
        let has = on_the_device(&s.lossy, id, own_read_fd(what, fd));
        Some((id, s.tick, has))
    });
    let r = real();
    if let (0, Some((id, began, has))) = (r, read.flatten()) {
        enter(|| {
            let from = at as usize / PAGE;
            let to = match len {
                0 => has.len(),
                _ => (at + len) as usize,
            };
            let mut st = state();
            let s = st.sessions.get_mut(sid)?.as_mut()?;
            came_through(s, id, (began, &has), from..to.div_ceil(PAGE));
            Some(())
        });
    }
    r
}

/// The device has the `pages` of file `id` as `has`, the file's bytes, held
/// them at the ticket `began` (`Sess::written`).
fn came_through(s: &mut Sess, id: Id, (began, has): (u64, &[u8]), pages: std::ops::Range<usize>) {
    let back = s.written.entry(id).or_default();
    for i in pages.start..pages.end.min(has.len().div_ceil(PAGE)) {
        if back.get(&i).is_none_or(|b| b.0 < began) {
            back.insert(i, (began, page_of(has, i)));
        }
    }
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
        lose(sid, fd, e, true);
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
    // answer.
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
            // What it covers is every page but the ones lost and written
            // by nobody since: those are clean to it.
            let mut bytes = own_read_fd(what, fd);
            if let (Some(id), Some(s)) = (id, st.sessions.get_mut(sid).and_then(|s| s.as_mut())) {
                bytes = covers(s, id, bytes);
                written_out(s, id);
                let flying = s.inflight.entry(id).or_default();
                flying.push((ticket, bytes.clone()));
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
    // return was laid over that loss (`on_the_device`), over a page whose own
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
            let laid = |s: &Sess| covers(s, *id, a.clone());
            if state().sessions[sid].as_ref().map(laid).as_ref() != Some(b) {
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
                let names = names.unwrap_or_default();
                s.dirs.entry(p.clone()).or_default().covered(ticket, &names);
                let newer = s
                    .ticks
                    .get(&Key::Dir(p.clone()))
                    .is_none_or(|&t| t < ticket);
                if newer {
                    s.ticks.insert(Key::Dir(p.clone()), ticket);
                    let l = s.dirs.entry(p.clone()).or_default();
                    // The changes read before this sync began are covered;
                    // those after it are not.
                    l.since.retain(|(t, _)| *t > ticket);
                    l.durable = l.on_the_device(names);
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
                        v.retain(|o| o.0 > ticket);
                    }
                    if let Some(cuts) = s.cut_to.get_mut(&id) {
                        cuts.retain(|c| c.0 >= ticket);
                    }
                    if let Some(back) = s.written.get_mut(&id) {
                        back.retain(|_, b| b.0 > ticket);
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
                l.lost.retain(|n, was| names.get(n) == was.stood.as_ref());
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
/// next file opened is given its number, and is owed nothing.
#[no_mangle]
pub unsafe extern "C" fn close(fd: c_int) -> c_int {
    if ACTIVE.load(Ordering::Acquire) != 0 {
        enter(|| {
            let mut st = state();
            let owed = |s: &Sess| {
                s.owed.iter().any(|&(o, _, _)| o == fd)
                    || s.wb.values().any(|r| r.open_at.contains(&fd))
            };
            let dup = if st.sessions.iter().flatten().any(owed) {
                std::fs::read_dir("/proc/self/fd")
                    .into_iter()
                    .flatten()
                    .flatten()
                    .filter_map(|e| e.file_name().to_str()?.parse::<c_int>().ok())
                    .find(|&o| o != fd && same_description(o, fd))
            } else {
                None
            };
            for s in st.sessions.iter_mut().flatten() {
                for at in 0..s.owed.len() {
                    if let ((o, id, e), Some(d)) = (s.owed[at], dup) {
                        if o == fd && !s.owed.iter().any(|&(o, x, _)| o == d && x == id) {
                            s.owed.push((d, id, e));
                        }
                    }
                }
                s.owed.retain(|&(o, _, _)| o != fd);
                for r in s.wb.values_mut() {
                    if r.open_at.contains(&fd) {
                        r.open_at.extend(dup);
                    }
                    r.open_at.retain(|&o| o != fd);
                }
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
            let others = std::fs::read_dir("/proc/self/fd")
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|e| e.file_name().to_str()?.parse::<c_int>().ok())
                .any(|o| o != fd && id_of_fd(o) == Some(id));
            if !others {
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
    ret_int(on_range(fd, (at, len), flags, || unsafe {
        libc::syscall(libc::SYS_sync_file_range, fd, at, len, flags)
    }))
}

/// # Safety
/// libc's `fstatfs`: a watched file stands on a device, whatever the
/// filesystem the test's directory is on, or on an overlay mount
/// (`Session::overlay`).
#[no_mangle]
pub unsafe extern "C" fn fstatfs(fd: c_int, st: *mut libc::statfs) -> c_int {
    // SAFETY: the system call of the function's own contract.
    let rc = unsafe { libc::syscall(libc::SYS_fstatfs, fd, st) } as c_int;
    if rc == 0 && ACTIVE.load(Ordering::Acquire) != 0 {
        let on = enter(|| {
            let sid = find(&fd_path(fd)?)?;
            state().sessions.get_mut(sid)?.as_ref().map(|s| s.overlay)
        });
        if let Some(overlay) = on.flatten() {
            let stands_on = if overlay {
                libc::OVERLAYFS_SUPER_MAGIC
            } else {
                libc::EXT4_SUPER_MAGIC
            };
            // SAFETY: the caller's buffer, which the call filled.
            unsafe { (*st).f_type = stands_on };
        }
    }
    rc
}

/// # Safety
/// libc's `statvfs`, which is made of the `statfs` call: over a watched path
/// the room a test gives the file system (`Session::room`).
#[no_mangle]
pub unsafe extern "C" fn statvfs(path: *const c_char, st: *mut libc::statvfs) -> c_int {
    // SAFETY: the system call of the function's own contract, into a buffer
    // of this function's; `st` is the caller's to fill.
    unsafe {
        let mut fs: libc::statfs = std::mem::zeroed();
        let rc = ret_int(libc::syscall(libc::SYS_statfs, path, &mut fs));
        if rc != 0 {
            return rc;
        }
        (*st).f_bsize = fs.f_bsize as _;
        (*st).f_frsize = fs.f_frsize as _;
        (*st).f_blocks = fs.f_blocks;
        (*st).f_bfree = fs.f_bfree;
        (*st).f_bavail = fs.f_bavail;
        (*st).f_files = fs.f_files;
        (*st).f_ffree = fs.f_ffree;
        (*st).f_favail = fs.f_ffree;
    }
    if ACTIVE.load(Ordering::Acquire) == 0 {
        return 0;
    }
    let said = enter(|| {
        let sid = find(&resolve(libc::AT_FDCWD, path)?)?;
        state().sessions.get_mut(sid)?.as_ref()?.room
    });
    match said.flatten() {
        None => 0,
        // SAFETY: as above.
        Some(Some(bytes)) => unsafe {
            (*st).f_frsize = 1;
            (*st).f_bavail = bytes;
            0
        },
        Some(None) => {
            // SAFETY: this thread's own error number.
            unsafe { *libc::__errno_location() = libc::ENOSYS };
            -1
        }
    }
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
    // SAFETY: the caller's place to move to, or none.
    let at = unsafe { to_at.as_ref() }.copied();
    // SAFETY: as `fsync`.
    on_fd_over(to, "splice", at, None, || unsafe {
        libc::syscall(libc::SYS_splice, from, from_at, to, to_at, n, flags)
    }) as isize
}

/// # Safety
/// libc's `write`.
#[no_mangle]
pub unsafe extern "C" fn write(fd: c_int, buf: *const c_void, n: usize) -> isize {
    // SAFETY: as `fsync`.
    on_fd_over(fd, "write", None, Some(n), || unsafe {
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
    on_fd_over(fd, "writev", None, Some(len), || unsafe {
        libc::syscall(libc::SYS_writev, fd, iov, n)
    }) as isize
}

/// # Safety
/// libc's `pwrite64`.
#[no_mangle]
pub unsafe extern "C" fn pwrite64(fd: c_int, buf: *const c_void, n: usize, at: i64) -> isize {
    // SAFETY: as `fsync`.
    on_fd_over(fd, "pwrite", Some(at), Some(n), || unsafe {
        libc::syscall(libc::SYS_pwrite64, fd, buf, n, at)
    }) as isize
}

/// The pages of `[at, at + n)` that were lost, just written: dirty again,
/// whatever they were written with, so the next sync covers them, but for a
/// page that stays lost (`Lost::first`).
fn written_again(fd: c_int, at: usize, n: usize) {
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
    let stays = s.keeps || s.unwritten_stays;
    // A write that reaches the file's end takes the length there with it.
    let len = std::fs::metadata(format!("/proc/self/fd/{fd}")).map_or(0, |m| m.len());
    if (at + n) as u64 >= len {
        s.short.remove(&id);
    }
    if let (Some(lost), true) = (s.lossy.get_mut(&id), n > 0) {
        for i in at / PAGE..(at + n).div_ceil(PAGE) {
            match lost.get_mut(&i) {
                Some(l) if stays && l.first() => l.dirty = true,
                _ => drop(lost.remove(&i)),
            }
        }
        if lost.is_empty() {
            s.lossy.remove(&id);
        }
    }
}

/// # Safety
/// libc's `pread`, by which the library reads a file onto pages of a mapping of
/// its own, and by which std reads nothing (`pread64`): no step, and a call a
/// rule may fail, as a page the device cannot read fails it.
#[no_mangle]
pub unsafe extern "C" fn pread(fd: c_int, buf: *mut c_void, n: usize, at: i64) -> isize {
    // SAFETY: the system call of the function's own contract.
    let real = || unsafe { libc::syscall(libc::SYS_pread64, fd, buf, n, at) } as isize;
    if ACTIVE.load(Ordering::Acquire) == 0 {
        return real();
    }
    let fault = enter(|| {
        let p = fd_path(fd)?;
        let mut st = state();
        let sid = session_of(&st, &p)?;
        let s = st.sessions.get_mut(sid)?.as_mut()?;
        let e = s.fault.as_mut()?("pread", &p)?;
        s.faults += 1;
        Some(e)
    });
    match fault.flatten() {
        Some(e) => failed(e) as isize,
        None => real(),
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
            return Some((Asked::Kept, sid, id, None));
        }
        let name = p.file_name().unwrap_or_default().to_string_lossy();
        let mut asked = Asked::Kernel;
        if let Some((_, came)) = s.keeps_once.as_mut().filter(|(n, _)| name.starts_with(n)) {
            if !std::mem::replace(came, true) {
                return Some((Asked::Kept, sid, id, None));
            }
            asked = Asked::All;
        }
        if let Some(lost) = s.lossy.get_mut(&id) {
            let to = std::fs::metadata(format!("/proc/self/fd/{fd}")).map_or(0, |m| m.len());
            // The lost pages of the range alone, each where it lies: another
            // thread may be writing the file's others, or have it mapped.
            let f = std::fs::OpenOptions::new()
                .write(true)
                .open(format!("/proc/self/fd/{fd}"))
                .expect("cutfs: the file opened to lay the device's bytes back");
            let end = if len == 0 {
                u64::MAX
            } else {
                (at + len) as u64
            };
            let mut back = Vec::new();
            lost.retain(|&i, l| {
                let from = (i * PAGE) as u64;
                let till = (from + PAGE as u64).min(to);
                if l.dirty || from < at as u64 || till > end || from >= till {
                    return true;
                }
                let device = &l.device[..(till - from) as usize];
                std::os::unix::fs::FileExt::write_all_at(&f, device, from)
                    .expect("cutfs: the device's bytes laid back");
                // Nothing of it is in the cache alone from here.
                back.push(i);
                false
            });
            if lost.is_empty() {
                s.lossy.remove(&id);
            }
            // The device reads as it did before the writes it refused: a cut
            // from here leaves nothing of them.
            if let Some(v) = s.over.get_mut(&id) {
                v.retain(|o| !back.contains(&(o.1 * SECTOR / PAGE)));
            }
        }
        let has = on_the_device(&s.lossy, id, own_read_fd("a drop", fd));
        s.tick += 1;
        Some((asked, sid, id, Some((s.tick, has))))
    });
    let Some((asked, sid, id, has)) = asked.flatten() else {
        return real();
    };
    let rc = match asked {
        Asked::Kept => 0,
        Asked::Kernel => real(),
        Asked::All => {
            let asked = Instant::now();
            loop {
                let rc = real();
                if rc != 0 || !cached(fd, at, len) {
                    break rc;
                }
                assert!(
                    asked.elapsed() < Duration::from_secs(20),
                    "the pages of a file stay"
                );
                std::thread::yield_now();
            }
        }
    };
    // The kernel gives a page back once it is written: where the cache has none
    // left of those asked for, the whole ones of the range and the file's last,
    // the device has them all.
    if let (0, Some((began, has))) = (rc, has) {
        enter(|| {
            if !cached(fd, at, len) {
                let mut st = state();
                let s = st.sessions.get_mut(sid)?.as_mut()?;
                let end = (at + len) as usize;
                let to = match len == 0 || end >= has.len() {
                    true => has.len().div_ceil(PAGE),
                    false => end / PAGE,
                };
                came_through(s, id, (began, &has), (at as usize).div_ceil(PAGE)..to);
            }
            Some(())
        });
    }
    rc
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
        // `fd` may be open for writing alone, which no mapping is made of.
        let read =
            std::fs::File::open(format!("/proc/self/fd/{fd}")).expect("cutfs: a file to count");
        let m = libc::mmap(
            std::ptr::null_mut(),
            n,
            libc::PROT_READ,
            libc::MAP_SHARED,
            std::os::fd::AsRawFd::as_raw_fd(&read),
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
    // SAFETY: the caller's place to copy to, or none.
    let at = unsafe { off_out.as_ref() }.copied();
    // SAFETY: as `fsync`.
    on_fd_over(fd_out, "copy_file_range", at, None, || unsafe {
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
    // SAFETY: as `fsync`.
    on_fd(out_fd, "sendfile", || unsafe {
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
    on_fd_over(fd, "pwritev", Some(at), Some(len), || unsafe {
        libc::syscall(libc::SYS_pwritev, fd, iov, n, at, 0)
    }) as isize
}

/// # Safety
/// libc's `ftruncate64`.
#[no_mangle]
pub unsafe extern "C" fn ftruncate64(fd: c_int, len: i64) -> c_int {
    let was = match ACTIVE.load(Ordering::Acquire) {
        0 => None,
        _ => enter(|| std::fs::metadata(format!("/proc/self/fd/{fd}")).map_or(0, |m| m.len())),
    }
    .unwrap_or(0);
    // SAFETY: as `fsync`.
    let r = ret_int(on_fd(fd, "ftruncate", || unsafe {
        libc::syscall(libc::SYS_ftruncate, fd, len)
    }));
    if r == 0 && was > len as u64 {
        cut_short(fd, len as usize);
    }
    if r == 0 && ACTIVE.load(Ordering::Acquire) > 0 {
        enter(|| {
            let id = id_of_fd(fd)?;
            for s in state().sessions.iter_mut().flatten() {
                s.short.remove(&id);
            }
            Some(())
        });
    }
    r
}

/// # Safety
/// libc's `fallocate`.
#[no_mangle]
pub unsafe extern "C" fn fallocate(fd: c_int, mode: c_int, at: i64, len: i64) -> c_int {
    // SAFETY: as `fsync`.
    ret_int(on_fd(fd, "fallocate", || unsafe {
        libc::syscall(libc::SYS_fallocate, fd, mode, at, len)
    }))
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
        cut_short(fd, 0);
    }
    fd
}

/// A file cut short to `len` bytes holds none of the pages past them that were
/// lost: what is written there goes to blocks of its own, as ext4 has it. The
/// page its end is in is written, its bytes past the end made zeroes.
fn cut_short(fd: c_int, len: usize) {
    enter(|| {
        let id = id_of_fd(fd)?;
        for s in state().sessions.iter_mut().flatten() {
            let cuts = s.cut_to.entry(id).or_default();
            cuts.retain(|c| c.1 < len);
            cuts.push((s.tick, len));
            if let Some(back) = s.written.get_mut(&id) {
                back.retain(|&i, _| i * PAGE < len);
                if let Some((_, last)) = back.get_mut(&(len / PAGE)) {
                    last[len % PAGE..].fill(0);
                }
            }
            if let Some(lost) = s.lossy.get_mut(&id) {
                lost.retain(|&i, _| i * PAGE < len);
                if lost.is_empty() {
                    s.lossy.remove(&id);
                }
            }
        }
        Some(())
    });
    if !len.is_multiple_of(PAGE) {
        enter(|| written_again(fd, len, 1));
    }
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
            past: Vec::new(),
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
            writeback: None,
            wb: HashMap::new(),
            after_sync: None,
            torn: Vec::new(),
            each: None,
            mark: 0,
            lossy: HashMap::new(),
            cut_to: HashMap::new(),
            short: HashMap::new(),
            written: HashMap::new(),
            keeps: false,
            unwritten_stays: false,
            names_stay_lost: false,
            keeps_once: None,
            no_lock: None,
            room: None,
            inflight: HashMap::new(),
            owed: Vec::new(),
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
    s.cut_to.clear();
    s.short.clear();
    s.written.clear();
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
                lost: BTreeMap::new(),
            },
        );
    }
    for (id, p) in paths {
        if let Some(b) = own_read("the watch's start", &p, true) {
            s.images.insert(id, b);
        }
    }
}

/// The files of `roots` in the order of their names, whatever order the file
/// system lists them in.
fn listed(roots: &[PathBuf]) -> Vec<PathBuf> {
    let of = |r: &PathBuf| std::fs::read_dir(r).unwrap();
    let mut v: Vec<PathBuf> = roots
        .iter()
        .flat_map(of)
        .map(|e| e.unwrap().path())
        .collect();
    v.sort();
    v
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

    /// The trails of the lives so far, a kill or a restore between each two,
    /// and this one's: what a failure past several of them is told by.
    pub fn whole_trail(&self) -> String {
        self.with(|s| [&s.past[..], &s.trail[..]].concat().join("\n"))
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

    /// From here an ask for a file's pages gives back none.
    pub fn keep_pages(&self) {
        self.with(|s| s.keeps = true);
    }

    /// The session's files stand on ext4: from here a page whose first write
    /// failed stays lost until it is given back, whatever is written over it
    /// and synced (`Lost::first`).
    pub fn unwritten_stays(&self) {
        self.with(|s| s.unwritten_stays = true);
    }

    /// From here a name that a failed sync of its directory was for stays as the
    /// device has it, whatever sync of the directory answers `Ok` after that one,
    /// until the name is changed again: Linux may drop what a failed sync was to
    /// write.
    pub fn names_stay_lost(&self) {
        self.with(|s| s.names_stay_lost = true);
    }

    /// The writeback of the pages `fails` takes, each by its file's name and
    /// its number, fails now with nobody asking, as the kernel's own may at any
    /// time between a write and a sync: of the pages that no sync has covered
    /// and no waited writeback has written, each of which the cache may still
    /// hold dirty. Recorded on each file that loses one as a write's failure is
    /// (`WbFault`). How many pages are lost by it.
    pub fn writeback_fails(&self, mut fails: impl FnMut(&str, usize) -> bool) -> usize {
        let roots = self.with(|s| s.roots.clone());
        let mut lost = 0;
        enter(|| {
            for p in listed(&roots) {
                let id = id_of(&p).expect("a listed file stands");
                let now = std::fs::read(&p).expect("a listed file reads");
                let name = p.file_name().unwrap().to_string_lossy();
                self.with(|s| {
                    let n = lose_pages(s, id, &now, false, &mut |i| fails(&name, i));
                    if n > 0 {
                        record(s, id, &format!("file, {name}"), libc::EIO);
                    }
                    lost += n;
                });
            }
        })
        .expect("not inside the layer");
        lost
    }

    /// The last write of each file whose name `named` takes landed and was
    /// answered with an error, owed as `writeback_fails` has it: the device has
    /// the file's bytes, and of its length what a sync had covered. No sync's
    /// `Ok` moves that, as on XFS, until the file is cut, to its own length or
    /// another, or a write lands at its end. How many files that leaves short.
    pub fn lengths_stay(&self, named: impl Fn(&str) -> bool) -> usize {
        let roots = self.with(|s| s.roots.clone());
        let mut n = 0;
        enter(|| {
            for p in listed(&roots) {
                let name = p.file_name().unwrap().to_string_lossy();
                let id = id_of(&p).expect("a listed file stands");
                let len = std::fs::metadata(&p).expect("a listed file stands").len();
                self.with(|s| {
                    let had = s.images.get(&id).map_or(0, |b| b.len());
                    if named(&name) && (had as u64) < len {
                        s.short.insert(id, had);
                        record(s, id, &format!("file, {name}"), libc::EIO);
                        n += 1;
                    }
                });
            }
        })
        .expect("not inside the layer");
        n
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

    /// From here the file system of a watched path says that it has `bytes`
    /// left, or, with none, that it does not say (`statvfs`). No step: a
    /// question changes nothing.
    pub fn room(&self, bytes: Option<u64>) {
        self.with(|s| s.room = Some(bytes));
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

    /// The calls the rule failed.
    pub fn faults(&self) -> u64 {
        self.with(|s| s.faults)
    }

    /// The pages of the watched directories' files that read otherwise than
    /// the device holds them, for a sync or a writeback that failed: each
    /// file's name and the page's place in it.
    pub fn lost_and_read(&self) -> Vec<(String, u64)> {
        let roots = self.with(|s| s.roots.clone());
        let mut found = Vec::new();
        for p in listed(&roots) {
            let Some(id) = id_of(&p) else { continue };
            let Some(lost) = self.with(|s| s.lossy.get(&id).cloned()) else {
                continue;
            };
            let now = std::fs::read(&p).unwrap();
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            found.extend(
                lost.iter()
                    .filter(|&(&i, l)| i * PAGE < now.len() && page_of(&now, i) != l.device)
                    .map(|(&i, _)| (name.clone(), (i * PAGE) as u64)),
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
        self.cut().lay(mode, to);
    }

    /// The cut taken, or one taken now where none is, of a session of one root:
    /// spent here, and the caller's to lay (`Cutoff::lay`, `Session::kill_at`).
    pub fn cut(&self) -> Cutoff {
        self.cut_now();
        self.check_names();
        self.with(|s| {
            assert_eq!(s.roots.len(), 1, "one root to lay");
            Cutoff {
                cut: s.cut.take().expect("a cut was taken"),
                root: s.roots[0].clone(),
                mark: s.mark,
            }
        })
    }

    /// From here the power is cut before every step and the life goes on, each
    /// cut kept for `cuts` with the number `mark` had been given last: every
    /// cut of one history, which a run of it for each cut would take as many
    /// runs as it has steps.
    pub fn cut_each(&self) {
        self.with(|s| s.each = Some(Vec::new()));
    }

    /// The number every cut from here on is kept with: how many commits the
    /// calls that have returned promise, say.
    pub fn mark(&self, n: u64) {
        self.with(|s| s.mark = n);
    }

    /// The cuts kept, in their order, and one as it stands; no more are taken.
    pub fn cuts(&self) -> Vec<Cutoff> {
        self.check_names();
        let n = self.steps() + 1;
        enter(|| take_each(self.sid, n, "the last cut".into())).expect("not inside the layer");
        self.with(|s| s.each.take())
            .expect("a cut before each step")
    }

    /// Write what stood at the cut into the watched directory, a flat one
    /// whose store is gone, as the death of the process alone leaves it:
    /// every write made is there, and what no sync covered is covered by
    /// none still, so a cut after it loses that as the first would have. A
    /// page whose writeback had failed is lost still, with nobody to tell: the
    /// descriptors died with the process, and an error no one was told of with
    /// the last of them (`WbFault`). The session goes on from there with no
    /// cut.
    pub fn kill(&self) {
        self.kill_at(&self.cut());
    }

    /// `kill` at a cut a session kept (`cut_each`), this one or another, as
    /// often as a test asks: one life killed at each of its steps, and one
    /// killed store met in many ways.
    pub fn kill_at(&self, at: &Cutoff) {
        enter(|| {
            let mut st = state();
            let s = st.sessions[self.sid].as_mut().expect("the session is open");
            assert_eq!(s.roots.len(), 1, "one root to lay");
            let root = s.roots[0].clone();
            let cut = &at.cut;
            let states = cut.dirs.get(&at.root).expect("the root was read").clone();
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
            let now = |id: Id| ids.get(&id).copied().unwrap_or(id);
            let lossy = cut.lossy.iter().map(|(&id, l)| (now(id), l.clone()));
            s.lossy = lossy.collect();
            s.short = cut.short.iter().map(|(&id, &n)| (now(id), n)).collect();
            WB_LIVE.fetch_sub(s.wb.len(), Ordering::AcqRel);
            s.wb.clear();
            // The files as the cut knew them, each under the identity it was
            // laid with; one no name reached at the cut keeps its own. What was
            // written over before the cut was so before every sync to come,
            // whichever session counted it.
            s.tick += 1;
            let tick = s.tick;
            let least = |c: &Shorter| c.first().map(|c| (tick, c.1)).into_iter().collect();
            let cut_to = cut.cut_to.iter().map(|(&id, c)| (now(id), least(c)));
            s.cut_to = cut_to.collect();
            let back = |(&id, b): (&Id, &Back)| {
                let b = b.iter().map(|(&i, w)| (i, (tick, w.1.clone())));
                (now(id), b.collect())
            };
            s.written = cut.written.iter().map(back).collect();
            for (&id, (synced, present)) in &cut.data {
                s.images.insert(now(id), synced.clone());
                if let Some(over) = cut.over.get(&id) {
                    let over = over.iter().map(|o| (tick, o.1, o.2.clone()));
                    s.over.insert(now(id), over.collect());
                }
                if !ids.contains_key(&id) {
                    s.gone.extend(present.clone().map(|b| (id, b)));
                }
            }
            let mut states: Vec<Listing> = states;
            for e in states.iter_mut().flat_map(|l| l.values_mut()) {
                e.id = now(e.id);
            }
            let d = s.dirs.get_mut(&root).expect("the root was read");
            d.durable = states.remove(0);
            d.since = states.into_iter().map(|l| (tick, l)).collect();
            s.torn.clear();
            s.inflight.clear();
            s.owed.clear();
            s.fault = None;
            s.steps = 0;
            s.cut = None;
            s.cut_at = None;
            s.life_over("-- killed".into());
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
            let mut rng = match mode {
                Mode::Drop => None,
                Mode::Tear(seed) => Some(Rng(seed | 1)),
            };
            let mut lost = Vec::new();
            let mut torn = Vec::new();
            for r in s.roots.clone() {
                clear(&r);
                let mut done: HashMap<Id, PathBuf> = HashMap::new();
                lay_at(&cut, &r, &r, &mut rng, &mut done, &mut torn);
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
            s.life_over(format!("-- the power gone, {mode:?}"));
            self.taken.store(false, Ordering::SeqCst);
            lost
        })
        .expect("not inside the layer")
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // Taken with the layer's lock and dropped without it: a hook may hold
        // a file, whose close comes here for it.
        let gone = {
            let mut st = state();
            let gone = st.sessions[self.sid].take();
            if let Some(s) = &gone {
                WB_LIVE.fetch_sub(s.wb.len(), Ordering::AcqRel);
            }
            ACTIVE.fetch_sub(1, Ordering::AcqRel);
            gone
        };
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

/// A cut a session kept, of its one root (`Session::cut_each`).
pub struct Cutoff {
    cut: Cut,
    root: PathBuf,
    /// The number given last before it (`Session::mark`).
    pub mark: u64,
}

impl Cutoff {
    /// The step it was taken before, and its call.
    pub fn step(&self) -> (u64, &str) {
        (self.cut.step, &self.cut.what)
    }

    /// Its state under `mode` written into `to`, an empty directory in no
    /// watched tree. The names it laid torn (`Session::torn`).
    pub fn lay(&self, mode: Mode, to: &Path) -> Vec<String> {
        let mut rng = match mode {
            Mode::Drop => None,
            Mode::Tear(seed) => Some(Rng(seed | 1)),
        };
        let mut torn = Vec::new();
        let done = &mut HashMap::new();
        enter(|| lay_at(&self.cut, &self.root, to, &mut rng, done, &mut torn))
            .expect("not inside the layer");
        torn
    }

    /// The state where the kernel had written back the names and, of the files,
    /// the ones `came` takes and no other, laid in `to` as `lay` does: each of
    /// them as it stood, but for its lost pages, and of every other what a sync
    /// covered.
    pub fn lay_but(&self, to: &Path, came: impl Fn(&str) -> bool) {
        self.lay_named(self.named() - 1, to, came)
    }

    /// How many states of the directory's names the cut can leave: as its last
    /// sync had them, and as each change since left them.
    pub fn named(&self) -> usize {
        self.cut.dirs[&self.root].len()
    }

    /// The names of the directory that stand for another file than its last sync
    /// covered under them, or for none: what a process killed at the cut leaves
    /// for a life after it to sync, though the files read the same.
    pub fn names_owed(&self) -> Vec<OsString> {
        let states = &self.cut.dirs[&self.root];
        let (synced, now) = (&states[0], &states[states.len() - 1]);
        let id = |of: &BTreeMap<OsString, Entry>, n: &OsString| of.get(n).map(|e| e.id);
        let names: BTreeSet<_> = synced.keys().chain(now.keys()).collect();
        let owed = names.into_iter().filter(|n| id(synced, n) != id(now, n));
        owed.cloned().collect()
    }

    /// As `lay_but`, under the names as the `n`-th of those states has them.
    pub fn lay_named(&self, n: usize, to: &Path, came: impl Fn(&str) -> bool) {
        enter(|| {
            for (name, e) in &self.cut.dirs[&self.root][n] {
                assert!(!e.dir, "a flat directory");
                let (synced, present) = &self.cut.data[&e.id];
                let bytes = match present {
                    Some(b) if came(&name.to_string_lossy()) => {
                        let on = on_the_device(&self.cut.lossy, e.id, b.clone());
                        &to_length(&self.cut.short, e.id, on)
                    }
                    _ => synced,
                };
                std::fs::write(to.join(name), bytes).expect("a file written");
            }
        })
        .expect("not inside the layer")
    }
}

/// The state of the watched directory `d` laid at `to`.
fn lay_at(
    cut: &Cut,
    d: &Path,
    to: &Path,
    rng: &mut Option<Rng>,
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
                rng,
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
        let present = present.map(|b| to_length(&cut.short, e.id, b));
        let bytes = match (rng.as_mut(), present) {
            (Some(r), Some(present)) if present != synced => {
                let over = cut.over.get(&e.id).map_or(&[][..], |v| v);
                let b = tear(&synced, &present, over, r);
                if b != synced && b != present {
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

/// One state of a file between its synced bytes and its present ones.
fn tear(synced: &[u8], present: &[u8], over: &[Over], r: &mut Rng) -> Vec<u8> {
    let len = if r.below(2) == 0 {
        synced.len()
    } else {
        present.len()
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
        let between: Vec<&Over> = over.iter().filter(|o| o.1 == i / SECTOR).collect();
        let pick = if !between.is_empty() && r.below(3) == 0 {
            between[r.below(between.len())].2.clone()
        } else if a == b {
            a
        } else if i >= synced.len() {
            // Past the synced length: the present bytes or none.
            if r.below(2) == 0 {
                b
            } else {
                vec![0u8; SECTOR]
            }
        } else if r.below(2) == 0 {
            a
        } else {
            b
        };
        let n = (len - i).min(SECTOR);
        out[i..i + n].copy_from_slice(&pick[..n]);
        i += SECTOR;
    }
    out
}
