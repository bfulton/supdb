//! The atomics the engine's lock-free protocols are written against: the
//! reader table's pins and epoch (`db::Readers`), the retire lists
//! (`db::RetireList`), the state pointer's publish, and a shared table's
//! stripes (`db::shared_lock`, `db::seq_begin`, `db::seq_kept`). Outside `cfg(loom)` these
//! are the standard library's types, re-exported, and nothing changes in
//! what is compiled. Under `cfg(loom)` they are `loom`'s, so that the
//! models in `db::loom_models` run the protocols' own code under the model
//! checker (`sh scripts/check.sh loom`).
//!
//! loom models an access made `SeqCst` as an acquire or a release, and
//! gives a fence alone sequentially consistent meaning (its documented
//! limit): a load may read past a newer store unless both stores were
//! `SeqCst`, and the store an atomic is made with is a release. The pins
//! and the sweeps are a Dekker pair of `SeqCst` accesses with no fence --
//! a store and then a load on each side -- which the memory model orders
//! and loom alone would report as a use after free. So under `cfg(loom)` a
//! `SeqCst` store, or a read-modify-write whose success is `SeqCst`, is
//! followed by a `SeqCst` fence: what an x86-64 processor executes for one
//! (`xchg`, a store and a full barrier). Nothing weaker is strengthened, so
//! an ordering weakened from `SeqCst` is a mutant the models still see. What
//! this mapping can hide is code that leans on a `SeqCst` access to order
//! the relaxed accesses around it, which the memory model does not give.

#[cfg(not(loom))]
pub(crate) use self::plain::Landing;
#[cfg(not(loom))]
pub(crate) use std::hint::spin_loop;
#[cfg(not(loom))]
pub(crate) use std::sync::atomic::{fence, AtomicBool, AtomicPtr, AtomicU64, AtomicUsize};

#[cfg(loom)]
pub(crate) use self::model::{
    fence, spin_loop, AtomicBool, AtomicPtr, AtomicU32, AtomicU64, AtomicUsize, Landing,
};

#[cfg(not(loom))]
mod plain {
    /// Where a barrier on every thread lands on a thread
    /// (`Readers::quiet_barrier`): the kernel's to arrange, and nothing here.
    pub(crate) struct Landing;

    impl Landing {
        pub(crate) fn new(_threads: usize) -> Landing {
            Landing
        }

        #[inline(always)]
        pub(crate) fn rendezvous(&self) {}
    }
}

/// Whether this is the model checker's build, for the one step it models
/// by other means than the engine takes (`Readers::quiet_barrier`: a barrier
/// on every thread, which loom has not, is a meeting with each of the
/// model's threads there, `Landing`).
pub(crate) const MODEL: bool = cfg!(loom);

/// A word a shared table's stripe is: the generic protocol's view of an
/// `AtomicU32`, so that the stripe's code runs over the table's own words
/// (`std`'s, some made from a record's bytes) and, under `cfg(loom)`, over
/// a model's.
pub(crate) trait LockWord {
    fn load(&self, order: std::sync::atomic::Ordering) -> u32;
    fn store(&self, v: u32, order: std::sync::atomic::Ordering);
    fn compare_exchange_weak(
        &self,
        current: u32,
        new: u32,
        success: std::sync::atomic::Ordering,
        failure: std::sync::atomic::Ordering,
    ) -> Result<u32, u32>;
}

impl LockWord for std::sync::atomic::AtomicU32 {
    #[inline(always)]
    fn load(&self, order: std::sync::atomic::Ordering) -> u32 {
        std::sync::atomic::AtomicU32::load(self, order)
    }
    #[inline(always)]
    fn store(&self, v: u32, order: std::sync::atomic::Ordering) {
        std::sync::atomic::AtomicU32::store(self, v, order)
    }
    #[inline(always)]
    fn compare_exchange_weak(
        &self,
        current: u32,
        new: u32,
        success: std::sync::atomic::Ordering,
        failure: std::sync::atomic::Ordering,
    ) -> Result<u32, u32> {
        std::sync::atomic::AtomicU32::compare_exchange_weak(self, current, new, success, failure)
    }
}

#[cfg(loom)]
mod model {
    // Spelled out where used, never brought in by a `use`: the door's rule
    // for code its build compiles out (tests/source.rs) reads a `use` of a
    // `sync` module as one that may take out a sync.
    type Ordering = std::sync::atomic::Ordering;

    pub(crate) fn fence(order: Ordering) {
        loom::sync::atomic::fence(order)
    }

    /// A barrier on every thread (`membarrier`) as the model sees one: the
    /// caller meets each other thread at a point between two of its steps
    /// (`hold`, which a model's thread takes around each step the barrier
    /// may not land inside), and what either did before the meeting is
    /// seen by what the other does after it -- the barrier's promise.
    /// A thread's meeting point is its own, so that two threads' steps
    /// order nothing between them.
    pub(crate) struct Landing(Vec<loom::sync::Mutex<()>>);

    impl Landing {
        pub(crate) fn new(threads: usize) -> Landing {
            Landing((0..threads).map(|_| loom::sync::Mutex::new(())).collect())
        }

        /// The barrier reaching every thread in turn: once each is between
        /// steps.
        pub(crate) fn rendezvous(&self) {
            for m in &self.0 {
                drop(m.lock().unwrap());
            }
        }

        /// A step of the thread on slot `at` that no barrier lands inside.
        #[allow(dead_code)]
        pub(crate) fn hold(&self, at: usize) -> loom::sync::MutexGuard<'_, ()> {
            self.0[at].lock().unwrap()
        }
    }

    /// A spin's turn, which under the model lets the other threads run.
    pub(crate) fn spin_loop() {
        loom::hint::spin_loop()
    }

    impl super::LockWord for AtomicU32 {
        fn load(&self, order: std::sync::atomic::Ordering) -> u32 {
            AtomicU32::load(self, order)
        }
        fn store(&self, v: u32, order: std::sync::atomic::Ordering) {
            AtomicU32::store(self, v, order)
        }
        fn compare_exchange_weak(
            &self,
            current: u32,
            new: u32,
            success: std::sync::atomic::Ordering,
            failure: std::sync::atomic::Ordering,
        ) -> Result<u32, u32> {
            AtomicU32::compare_exchange_weak(self, current, new, success, failure)
        }
    }

    /// The fence a `SeqCst` write is followed by under the model (the
    /// module's doc).
    fn after(order: Ordering) {
        if order == Ordering::SeqCst {
            loom::sync::atomic::fence(Ordering::SeqCst);
        }
    }

    macro_rules! int {
        ($name:ident, $t:ty) => {
            pub(crate) struct $name(loom::sync::atomic::$name);

            #[allow(dead_code)]
            impl $name {
                pub(crate) fn new(v: $t) -> $name {
                    $name(loom::sync::atomic::$name::new(v))
                }
                pub(crate) fn load(&self, order: Ordering) -> $t {
                    self.0.load(order)
                }
                pub(crate) fn store(&self, v: $t, order: Ordering) {
                    self.0.store(v, order);
                    after(order);
                }
                pub(crate) fn swap(&self, v: $t, order: Ordering) -> $t {
                    let r = self.0.swap(v, order);
                    after(order);
                    r
                }
                pub(crate) fn fetch_add(&self, v: $t, order: Ordering) -> $t {
                    let r = self.0.fetch_add(v, order);
                    after(order);
                    r
                }
                pub(crate) fn fetch_sub(&self, v: $t, order: Ordering) -> $t {
                    let r = self.0.fetch_sub(v, order);
                    after(order);
                    r
                }
                pub(crate) fn compare_exchange(
                    &self,
                    current: $t,
                    new: $t,
                    success: Ordering,
                    failure: Ordering,
                ) -> Result<$t, $t> {
                    let r = self.0.compare_exchange(current, new, success, failure);
                    if r.is_ok() {
                        after(success);
                    }
                    r
                }
                pub(crate) fn compare_exchange_weak(
                    &self,
                    current: $t,
                    new: $t,
                    success: Ordering,
                    failure: Ordering,
                ) -> Result<$t, $t> {
                    let r = self.0.compare_exchange_weak(current, new, success, failure);
                    if r.is_ok() {
                        after(success);
                    }
                    r
                }
            }

            impl std::fmt::Debug for $name {
                fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str(stringify!($name))
                }
            }
        };
    }

    int!(AtomicU32, u32);
    int!(AtomicU64, u64);
    int!(AtomicUsize, usize);

    pub(crate) struct AtomicBool(loom::sync::atomic::AtomicBool);

    impl Default for AtomicBool {
        fn default() -> AtomicBool {
            AtomicBool(loom::sync::atomic::AtomicBool::new(false))
        }
    }

    #[allow(dead_code)]
    impl AtomicBool {
        pub(crate) fn new(v: bool) -> AtomicBool {
            AtomicBool(loom::sync::atomic::AtomicBool::new(v))
        }
        pub(crate) fn load(&self, order: Ordering) -> bool {
            self.0.load(order)
        }
        pub(crate) fn store(&self, v: bool, order: Ordering) {
            self.0.store(v, order);
            after(order);
        }
        pub(crate) fn swap(&self, v: bool, order: Ordering) -> bool {
            let r = self.0.swap(v, order);
            after(order);
            r
        }
    }

    pub(crate) struct AtomicPtr<T>(loom::sync::atomic::AtomicPtr<T>);

    #[allow(dead_code)]
    impl<T> AtomicPtr<T> {
        pub(crate) fn new(p: *mut T) -> AtomicPtr<T> {
            AtomicPtr(loom::sync::atomic::AtomicPtr::new(p))
        }
        pub(crate) fn load(&self, order: Ordering) -> *mut T {
            self.0.load(order)
        }
        pub(crate) fn store(&self, p: *mut T, order: Ordering) {
            self.0.store(p, order);
            after(order);
        }
        pub(crate) fn swap(&self, p: *mut T, order: Ordering) -> *mut T {
            let r = self.0.swap(p, order);
            after(order);
            r
        }
        pub(crate) fn compare_exchange(
            &self,
            current: *mut T,
            new: *mut T,
            success: Ordering,
            failure: Ordering,
        ) -> Result<*mut T, *mut T> {
            let r = self.0.compare_exchange(current, new, success, failure);
            if r.is_ok() {
                after(success);
            }
            r
        }
        pub(crate) fn compare_exchange_weak(
            &self,
            current: *mut T,
            new: *mut T,
            success: Ordering,
            failure: Ordering,
        ) -> Result<*mut T, *mut T> {
            let r = self.0.compare_exchange_weak(current, new, success, failure);
            if r.is_ok() {
                after(success);
            }
            r
        }
    }
}
