//! The library's error: what a caller matches on (`ErrorKind`), the words
//! that say what failed, and what failed under it (`source()`).
//!
//! One word, an `io::Error` inside: it converts to and from `io::Error` by a
//! move, so a caller that wants `io::Error` takes it with `?`. Its kind is
//! read from the error inside when it is asked for, never stored.

use std::fmt;

/// What a caller is answered with where a call of the library fails.
pub struct Error(std::io::Error);

/// The library's `Result`.
pub type Result<T> = std::result::Result<T, Error>;

// One word, as `io::Error` is: a call's answer is no larger for the type.
const _: () = assert!(std::mem::size_of::<Error>() == std::mem::size_of::<std::io::Error>());
const _: () = assert!(std::mem::align_of::<Error>() == std::mem::align_of::<std::io::Error>());
const _: () =
    assert!(std::mem::size_of::<Result<()>>() == std::mem::size_of::<std::io::Result<()>>());

/// What kind of failure an `Error` is: the one thing a caller matches on.
/// New kinds may come, so a match has an arm for the rest.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ErrorKind {
    /// The system's answer to a step of the store's: a device's error, a
    /// limit of the process's (descriptors, memory), a file's permission,
    /// a failed sync that the store does not keep (`Kept`), as a checkpoint's.
    /// Its code, where the system gave one, is `Error::raw_os_error`.
    Io,
    /// Bytes the store refuses: a checksum that does not hold, a record or a
    /// file of a shape the store does not write, a file its own records name
    /// and the directory does not hold -- the store's damage even where the
    /// system's `ENOENT` is under it (`Error::raw_os_error`).
    Damaged,
    /// What the call would make is there already: `Db::create` over a
    /// store, or over a directory that holds anything but an unfinished
    /// creation; a checkpoint into a path that exists.
    Exists,
    /// `Db::open` where there is no store: a missing or empty directory, or
    /// one that holds nothing of a store.
    NoStore,
    /// The store is open elsewhere: its `LOCK` is held under `flock`, by
    /// another process or by another open of it in this one, or, for a store
    /// under a cipher, this process holds it open already. Or another program
    /// holds the store's directory locked, or another checkpoint is being made
    /// to the same path (`Db::checkpoint`).
    Locked,
    /// The call is refused as asked: a key or a value longer than a store
    /// holds, an argument of a call out of its range, a write through a
    /// handle that holds a snapshot or in a store not opened with
    /// `Atomicity::Write`.
    Refused,
    /// A store, a file or a mode this release does not read or make: a
    /// newer release's, an option out of its bounds, or a combination of
    /// options it refuses.
    Unsupported,
    /// The key or the cipher does not fit the store: the wrong one, none
    /// given for a store kept under one, or one given for a store kept in
    /// the clear.
    WrongKey,
    /// A failure the store keeps until it is opened again, as a failed sync
    /// is: every `commit`, `sync`, `flush`, `settle` and `close` after it
    /// answers this, with the failure's own words in it. A write refused
    /// before it is told of first, by the next `commit`, `sync` or `flush`,
    /// where no call has told of it yet.
    Kept,
    /// The library's own: one of its threads gone, or a state it should not
    /// reach.
    Internal,
}

impl ErrorKind {
    /// The kind's name, as `Debug` writes it and as JavaScript is given it.
    pub fn name(self) -> &'static str {
        match self {
            ErrorKind::Io => "Io",
            ErrorKind::Damaged => "Damaged",
            ErrorKind::Exists => "Exists",
            ErrorKind::NoStore => "NoStore",
            ErrorKind::Locked => "Locked",
            ErrorKind::Refused => "Refused",
            ErrorKind::Unsupported => "Unsupported",
            ErrorKind::WrongKey => "WrongKey",
            ErrorKind::Kept => "Kept",
            ErrorKind::Internal => "Internal",
        }
    }

    /// The kind as a number across an interface that takes one, the
    /// browser's: its place in the list
    /// above, which only grows at its end.
    pub fn code(self) -> u32 {
        self as u32
    }
}

impl fmt::Display for ErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// The library's mark of the kind an error is answered as, where the
/// `io::ErrorKind` it is made with is one other failures are made with too:
/// a kept failure's answer (`Kept`), an open where there is no store
/// (`NoStore`, `NotFound`, which a missing file also is), an open of a
/// store this process has open (`Locked`, `AlreadyExists`, which a store
/// created over also is). The error inside, with its words and what it
/// carries under them.
#[derive(Debug)]
struct Marked(ErrorKind, std::io::Error);

impl fmt::Display for Marked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.1.fmt(f)
    }
}

impl std::error::Error for Marked {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.1.source()
    }
}

/// `e` marked as answered by `kind`: of its own `io::ErrorKind`, its words
/// and its source.
#[cold]
pub(crate) fn marked(kind: ErrorKind, e: std::io::Error) -> std::io::Error {
    std::io::Error::new(e.kind(), Marked(kind, e))
}

/// The system's answer to a call on a file: `words` say what was being done
/// and to which, and `cause` is the answer.
#[cfg(not(target_family = "wasm"))]
#[derive(Debug)]
struct OfFile {
    words: String,
    cause: std::io::Error,
}

#[cfg(not(target_family = "wasm"))]
impl fmt::Display for OfFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.words, self.cause)
    }
}

#[cfg(not(target_family = "wasm"))]
impl std::error::Error for OfFile {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.cause)
    }
}

/// `cause` with `words` before it, of its kind.
#[cold]
#[cfg(not(target_family = "wasm"))]
pub(crate) fn of_file(cause: std::io::Error, words: String) -> std::io::Error {
    std::io::Error::new(cause.kind(), OfFile { words, cause })
}

/// Whether `e` is the system's answer, or a bare kind, and neither it nor an
/// error under it says the file it was about.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn wants_file(e: &std::io::Error) -> bool {
    if e.get_ref().is_some() && raw_code(e).is_none() {
        return false;
    }
    let mut at: Option<&(dyn std::error::Error + 'static)> = Some(e);
    while let Some(s) = at {
        let io = s.downcast_ref::<std::io::Error>();
        if io
            .and_then(|e| e.get_ref())
            .is_some_and(|p| p.is::<OfFile>())
        {
            return false;
        }
        at = s.source();
    }
    true
}

/// `e`, met `doing` something to the file at `path`, with the two said where
/// it wants them (`wants_file`). `path` is a place in a directory: a name of
/// the engine's, which carries keys, goes through `vault::said`, and so does
/// a failed sync, whose mark it keeps.
#[cold]
#[inline(never)]
#[cfg(not(target_family = "wasm"))]
pub(crate) fn said_at(e: std::io::Error, doing: &str, path: &std::path::Path) -> std::io::Error {
    if !wants_file(&e) {
        return e;
    }
    of_file(e, format!("{doing} {}", path.display()))
}

/// The raw code the system answered with, on `e` or on any error under it.
pub(crate) fn raw_code(e: &std::io::Error) -> Option<i32> {
    let mut at: &(dyn std::error::Error + 'static) = e;
    loop {
        if let Some(c) = at
            .downcast_ref::<std::io::Error>()
            .and_then(std::io::Error::raw_os_error)
        {
            return Some(c);
        }
        at = at.source()?;
    }
}

/// The kind `e` is answered as: the library's mark where it made one
/// (`marked`), damage where it says bytes were refused, the system's
/// where the system's code is under it, and otherwise by the kind the
/// library made it with. Every kind the library makes an error of has
/// its arm here (`tests/source.rs` holds it); one it does not make is the
/// library's own, never taken for the system's.
#[cold]
#[inline(never)]
fn kind_of(e: &std::io::Error) -> ErrorKind {
    use std::io::ErrorKind as K;
    if let Some(Marked(kind, _)) = e.get_ref().and_then(|p| p.downcast_ref::<Marked>()) {
        return *kind;
    }
    // Bytes refused are the library's verdict whatever it met on the way,
    // a missing file's code under a segment its record names included: no
    // code of the system's is either of these kinds.
    if matches!(e.kind(), K::InvalidData | K::UnexpectedEof) {
        return ErrorKind::Damaged;
    }
    if raw_code(e).is_some() {
        return ErrorKind::Io;
    }
    match e.kind() {
        K::AlreadyExists => ErrorKind::Exists,
        K::NotFound => ErrorKind::NoStore,
        K::WouldBlock => ErrorKind::Locked,
        K::InvalidInput => ErrorKind::Refused,
        K::Unsupported => ErrorKind::Unsupported,
        K::PermissionDenied => ErrorKind::WrongKey,
        K::NotADirectory
        | K::DirectoryNotEmpty
        | K::StorageFull
        | K::OutOfMemory
        | K::WriteZero
        | K::Interrupted => ErrorKind::Io,
        K::Other => ErrorKind::Internal,
        // A kind the library makes no error of: its own, never the
        // system's.
        _ => ErrorKind::Internal,
    }
}

impl Error {
    /// What kind of failure this is.
    pub fn kind(&self) -> ErrorKind {
        kind_of(&self.0)
    }

    /// The code the system answered with, where a step of the store met
    /// one: on this error or on any under it.
    pub fn raw_os_error(&self) -> Option<i32> {
        raw_code(&self.0)
    }

    /// The error as `io::Error`, borrowed.
    pub fn as_io(&self) -> &std::io::Error {
        &self.0
    }

    /// The error as `io::Error`: the same error, moved.
    pub fn into_io(self) -> std::io::Error {
        self.0
    }
}

impl From<std::io::Error> for Error {
    #[inline(always)]
    fn from(e: std::io::Error) -> Error {
        Error(e)
    }
}

impl From<Error> for std::io::Error {
    #[inline(always)]
    fn from(e: Error) -> std::io::Error {
        e.0
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.say(f)
    }
}

impl Error {
    /// The error's words, and behind them the limit a caller raises where
    /// the system's code says one was met and not which. Out of line: laid
    /// in a caller that words the errors of its reads, it was an
    /// instruction a read there.
    #[cold]
    #[inline(never)]
    fn say(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)?;
        #[cfg(unix)]
        match self.raw_os_error() {
            Some(libc::EMFILE) => {
                f.write_str("; the process's limit of open files is `ulimit -n`")?
            }
            #[cfg(target_os = "linux")]
            Some(libc::ENOMEM) => f.write_str(
                "; a process of many mappings meets this at `vm.max_map_count`, whatever memory \
                 is free, and `/proc/PID/maps` has a line for each it holds: raise the limit, or \
                 make fewer and larger segments with `Options::partition_bytes`",
            )?,
            _ => {}
        }
        Ok(())
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Error")
            .field("kind", &self.kind())
            .field("words", &self.to_string())
            .finish()
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.0.source()
    }
}
