//! The probe's heap: a block is of a power of two, off a list of the thread
//! that asks, and goes onto the list of the thread that frees it, so that what
//! one thread counts follows its own calls alone. glibc's heap is the threads'
//! together: a block the counted thread allocated and a seal's or a merge's
//! freed joined its neighbours there before or after its next call, and the
//! calls that found the heap so counted a twentieth more in one run of ten. A
//! block lies in its page where its thread's calls put it, too.
//!
//! It stands under C's own names, in assembly: the engine's calls reach it as
//! they reach glibc's, and a link that optimizes the whole program does not see
//! through one, so that the engine's code around each is as it ships.
//!
//! Where a block lies in its page moves a count as well: libc's compare of a few
//! bytes takes four instructions more where the low bits of its two addresses or
//! together near a page's end, and its copy two where they lie close, so that
//! what a store's own thread allocated, and when, was in the count of a read. A
//! probe says the fewest bytes a block of its heap has (`super::HEAP_LEAST`):
//! at a page or more every block begins a page, and each byte of one has the
//! same low bits in every run (`placed`).
//!
//! `scripts/cost-diff.py` holds its functions as it holds glibc's.

use std::cell::Cell;
use std::ffi::c_void;
use std::ptr::null_mut;

thread_local! {
    /// The blocks of `1 << i` bytes each, linked by their first word.
    static FREE: [Cell<*mut u8>; 48] = const { [const { Cell::new(null_mut()) }; 48] };
    /// What is left of the thread's last piece from the kernel: where, bytes.
    static PIECE: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
}
const PIECE_BYTES: usize = 1 << 22;
/// What lies before the bytes a caller has: where the block begins, and the
/// power of two it is of.
const HEAD: usize = 16;

fn mapped(bytes: usize) -> *mut u8 {
    // SAFETY: fresh pages of the kernel's choosing.
    let p = unsafe {
        libc::mmap(
            null_mut(),
            bytes,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    if p == libc::MAP_FAILED {
        return null_mut();
    }
    p.cast()
}

/// A block of `1 << i` bytes, off the thread's list or fresh, at a multiple of
/// the smaller of its size and a page.
fn block(i: usize) -> *mut u8 {
    let bytes = 1usize << i;
    let head = FREE.with(|f| f[i].get());
    if !head.is_null() {
        // SAFETY: a block on the list, whose first word is the next's.
        FREE.with(|f| f[i].set(unsafe { head.cast::<*mut u8>().read() }));
        return head;
    }
    if bytes >= PIECE_BYTES {
        return mapped(bytes);
    }
    let (at, left) = PIECE.get();
    let skip = at.wrapping_neg() & (bytes.min(4096) - 1);
    if left >= skip + bytes {
        PIECE.set((at + skip + bytes, left - skip - bytes));
        return (at + skip) as *mut u8;
    }
    let p = mapped(PIECE_BYTES);
    if !p.is_null() {
        PIECE.set((p as usize + bytes, PIECE_BYTES - bytes));
    }
    p
}

/// `size` bytes at a multiple of `align`, a power of two of `HEAD` or more.
#[inline(never)]
fn own_aligned(size: usize, align: usize) -> *mut u8 {
    let i = (size + align).max(super::HEAP_LEAST).next_power_of_two();
    let i = i.trailing_zeros() as usize;
    let b = block(i);
    if b.is_null() {
        return b;
    }
    let at = (b as usize + HEAD).next_multiple_of(align);
    // SAFETY: inside the block, which is of `size + align` bytes or more and
    // begins at a multiple of `HEAD`.
    unsafe { ((at - HEAD) as *mut (*mut u8, usize)).write((b, i)) };
    at as *mut u8
}

#[inline(never)]
extern "C" fn malloc(size: usize) -> *mut c_void {
    own_aligned(size, HEAD).cast()
}

#[inline(never)]
extern "C" fn calloc(n: usize, each: usize) -> *mut c_void {
    let Some(size) = n.checked_mul(each) else {
        return null_mut();
    };
    let p = own_aligned(size, HEAD);
    if !p.is_null() {
        // SAFETY: `size` bytes just given. A block off the list is not zero.
        unsafe { p.write_bytes(0, size) };
    }
    p.cast()
}

/// # Safety
/// `p` is null or a block's of this allocator, and the caller's to give.
#[inline(never)]
unsafe extern "C" fn free(p: *mut c_void) {
    if p.is_null() {
        return;
    }
    // SAFETY: what `own_aligned` wrote before the bytes it gave.
    let (b, i) = unsafe { p.byte_sub(HEAD).cast::<(*mut u8, usize)>().read() };
    FREE.with(|f| {
        // SAFETY: the block's first word, which nothing else holds now.
        unsafe { b.cast::<*mut u8>().write(f[i].get()) };
        f[i].set(b);
    });
}

/// # Safety
/// As `free`.
#[inline(never)]
unsafe extern "C" fn realloc(p: *mut c_void, size: usize) -> *mut c_void {
    if p.is_null() {
        return malloc(size);
    }
    // SAFETY: what `own_aligned` wrote before the bytes it gave.
    let (b, i) = unsafe { p.byte_sub(HEAD).cast::<(*mut u8, usize)>().read() };
    let had = b as usize + (1 << i) - p as usize;
    if size <= had && size * 4 >= had {
        return p;
    }
    let q = malloc(size);
    if !q.is_null() {
        // SAFETY: the lesser of the two blocks' bytes, and `p` given up.
        unsafe {
            std::ptr::copy_nonoverlapping(p.cast::<u8>(), q.cast::<u8>(), size.min(had));
            free(p);
        }
    }
    q
}

/// # Safety
/// `to` is the caller's to write.
#[inline(never)]
unsafe extern "C" fn posix_memalign(to: *mut *mut c_void, align: usize, size: usize) -> i32 {
    let p = own_aligned(size, align.max(HEAD));
    if p.is_null() {
        return libc::ENOMEM;
    }
    // SAFETY: the caller's word.
    unsafe { to.write(p.cast()) };
    0
}

#[inline(never)]
extern "C" fn aligned_alloc(align: usize, size: usize) -> *mut c_void {
    own_aligned(size, align.max(HEAD)).cast()
}

#[inline(never)]
extern "C" fn memalign(align: usize, size: usize) -> *mut c_void {
    own_aligned(size, align.max(HEAD)).cast()
}

std::arch::global_asm!(
    ".globl malloc", ".type malloc,@function", "malloc: jmp {malloc}", ".size malloc, . - malloc",
    ".globl calloc", ".type calloc,@function", "calloc: jmp {calloc}", ".size calloc, . - calloc",
    ".globl free", ".type free,@function", "free: jmp {free}", ".size free, . - free",
    ".globl realloc", ".type realloc,@function", "realloc: jmp {realloc}", ".size realloc, . - realloc",
    ".globl posix_memalign", ".type posix_memalign,@function", "posix_memalign: jmp {posix_memalign}", ".size posix_memalign, . - posix_memalign",
    ".globl aligned_alloc", ".type aligned_alloc,@function", "aligned_alloc: jmp {aligned_alloc}", ".size aligned_alloc, . - aligned_alloc",
    ".globl memalign", ".type memalign,@function", "memalign: jmp {memalign}", ".size memalign, . - memalign",
    malloc = sym malloc,
    calloc = sym calloc,
    free = sym free,
    realloc = sym realloc,
    posix_memalign = sym posix_memalign,
    aligned_alloc = sym aligned_alloc,
    memalign = sym memalign,
);

/// Holds the heap to where its blocks lie: each `HEAD` bytes past a multiple of
/// `least`, whatever its size and the thread that asked.
pub fn placed(least: usize) {
    let places = move || {
        [1usize, 24, 100, 4080, 5000, 1 << 20].map(|n| {
            // SAFETY: C's calls, one block made and given back.
            unsafe {
                let p = libc::malloc(std::hint::black_box(n));
                libc::free(p);
                p as usize % least
            }
        })
    };
    let other = std::thread::spawn(places).join();
    let other = other.expect("a thread that asks");
    let held = [[HEAD % least; 6]; 2];
    assert_eq!([places(), other], held, "a block's place in its page");
}
