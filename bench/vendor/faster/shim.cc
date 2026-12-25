// A C interface over FASTER's C++ key-value store (`FasterKv`), for the
// bench's `faster` arm: the suite's shape alone, 16-byte keys and 100-byte
// values, so nothing is serialized and no length is carried.
//
// FASTER is Microsoft's (github.com/microsoft/FASTER, MIT). Its sources are
// not this repository's: `scripts/faster.sh` fetches them to `src/` beside
// this file at the commit `PIN` names, upstream's last, the repository being
// no longer maintained (its successor is Garnet's Tsavorite, in C#). This
// is its C++ store, the one an in-process Rust arm can link.
//
// What the arm asks of it, and how:
// - Keys hash with FASTER's own hash (`FasterHash::compute`), the 16 bytes as
//   eight elements of two, as its own tests hash 16-bit elements.
// - Values carry a generation word ahead of the 100 bytes: an in-place
//   update (`PutAtomic`) locks it, copies and moves it on, and a read of a
//   record in the mutable region (`GetAtomic`) retries while it is locked
//   or moved. That is the pattern FASTER's own tests use for values wider
//   than a machine word (`GenLock`, `test/test_types.h`); without it an
//   update could only be a copy to the tail, which is not how FASTER is
//   meant to run, and a reader could see half a value.
// - Each thread that touches the store runs a session (`StartSession` on
//   the thread, `StopSession` before it ends), refreshing its epoch every
//   64 operations and completing pending operations every 1,600, the
//   cadence of FASTER's own benchmark (`benchmark-dir/benchmark.h`).
// - A read-modify-write is FASTER's own `Rmw` (`fkv_rmw`): one lookup, the
//   old bytes copied out and the new ones written under the same lock.
// - A read that goes pending (a record not in memory) is completed before
//   it returns, so the caller's buffer is filled when it returns.
// - Durability is CPR's, as FASTER runs it: an index checkpoint once, on
//   the store as opened (`fkv_checkpoint_index`, before anything is
//   timed), and at the first `sync` a hybrid-log checkpoint
//   (`fkv_checkpoint`, FASTER's fold-over), returning when FASTER's writes
//   of it are done. Recovery takes an index and a log checkpoint of one
//   version, and each checkpoint of the log moves the version on, so the
//   index taken at the open serves the first log checkpoint alone: a later
//   `sync` takes a full checkpoint, index and log. FASTER writes with
//   `O_DIRECT` and asks the device for no flush, so what a drive holds in
//   a volatile cache is its own.
// - Its index, its log's pages and its overflow buckets are on pages of
//   2 MiB, as Supdb's shared table is: FASTER takes each from `aligned_alloc`
//   and asks for no such page, so the call is named here and a block of
//   2 MiB or more is aligned to one and advised, where the open asks (`fkv_open`).

#include <atomic>
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <mutex>
#include <string>
#include <vector>

#include <sys/mman.h>

static constexpr size_t kHugePage = 2u << 20;
/// Whether FASTER's blocks are advised. FASTER's allocator has no store to
/// ask, so it is one word for the stores that stand open, and an open that
/// asks otherwise beside them is refused (`fkv_open`).
static std::atomic<bool> huge_pages{ true };
/// Held by an open and a close whole, and what guards `stores_open`.
static std::mutex opening;
static int stores_open = 0;

/// `aligned_alloc`, a block of a huge page or more on huge pages. Freed by
/// `free`, as the other is. Out of line and declared to hand out fresh
/// memory, which the compiler knows of the other: FASTER makes a page of 64
/// MiB of buckets where it is allocated (`FixedPageArray::AddPage`), and in
/// memory another pointer might reach the compiler makes it on the stack
/// first.
__attribute__((noinline, malloc, alloc_align(1), alloc_size(2)))
static void* aligned_alloc_paged(size_t alignment, size_t size) {
  if (size < kHugePage || !huge_pages.load(std::memory_order_relaxed)) {
    return ::aligned_alloc(alignment, size);
  }
  const size_t whole = (size + kHugePage - 1) / kHugePage * kHugePage;
  void* p = ::aligned_alloc(alignment < kHugePage ? kHugePage : alignment, whole);
  // Refused where the kernel has no such pages: the block is as good.
  if (p != nullptr) ::madvise(p, whole, MADV_HUGEPAGE);
  return p;
}

// FASTER's own headers name the call after this: `core::aligned_alloc`, and
// the global one it makes.
#define aligned_alloc aligned_alloc_paged
#include "core/faster.h"
#include "device/file_system_disk.h"

using namespace FASTER::core;

typedef FASTER::environment::QueueIoHandler handler_t;
typedef FASTER::device::FileSystemDisk<handler_t, 1073741824ull> disk_t;

static constexpr uint32_t kKey = 16;
static constexpr uint32_t kValue = 100;

/// Two bytes at a time, since FASTER's hash multiplies once an element.
class Key {
 public:
  explicit Key(const uint8_t* b) { std::memcpy(k_, b, kKey); }
  Key(const Key& other) { std::memcpy(k_, other.k_, kKey); }
  inline static constexpr uint32_t size() { return static_cast<uint32_t>(sizeof(Key)); }
  inline KeyHash GetHash() const {
    return KeyHash{ Utility::FasterHash::compute(k_, kKey / 2) };
  }
  inline bool operator==(const Key& other) const { return std::memcmp(k_, other.k_, kKey) == 0; }
  inline bool operator!=(const Key& other) const { return !(*this == other); }

 private:
  uint16_t k_[kKey / 2];
};

class Value {
 public:
  Value() : gen_{ 0 } {}
  Value(const Value& other) : gen_{ other.gen_.load() } { std::memcpy(d_, other.d_, kValue); }
  inline static constexpr uint32_t size() { return static_cast<uint32_t>(sizeof(Value)); }

  /// Even: at rest. Odd: an in-place update is copying.
  std::atomic<uint64_t> gen_;
  uint8_t d_[kValue];
};

class ReadContext : public IAsyncContext {
 public:
  typedef Key key_t;
  typedef Value value_t;
  ReadContext(const uint8_t* key, uint8_t* out) : key_{ key }, out_{ out }, found_{ false } {}
  ReadContext(const ReadContext& other)
    : key_{ other.key_ }, out_{ other.out_ }, found_{ other.found_ } {}
  inline const Key& key() const { return key_; }
  /// A record in the read-only region: nobody writes it in place.
  inline void Get(const value_t& value) {
    std::memcpy(out_, value.d_, kValue);
    found_ = true;
  }
  /// A record in the mutable region: copied between two equal, even
  /// generations.
  inline void GetAtomic(const value_t& value) {
    uint64_t g1, g2;
    do {
      g1 = value.gen_.load(std::memory_order_acquire);
      if (g1 & 1) continue;
      std::memcpy(out_, value.d_, kValue);
      std::atomic_thread_fence(std::memory_order_acquire);
      g2 = value.gen_.load(std::memory_order_relaxed);
      if (g1 == g2) break;
    } while (true);
    found_ = true;
  }
  bool found() const { return found_; }

 protected:
  Status DeepCopy_Internal(IAsyncContext*& context_copy) {
    return IAsyncContext::DeepCopy_Internal(*this, context_copy);
  }

 private:
  Key key_;
  uint8_t* out_;
  bool found_;
};

class UpsertContext : public IAsyncContext {
 public:
  typedef Key key_t;
  typedef Value value_t;
  UpsertContext(const uint8_t* key, const uint8_t* value) : key_{ key } {
    std::memcpy(v_, value, kValue);
  }
  UpsertContext(const UpsertContext& other) : key_{ other.key_ } {
    std::memcpy(v_, other.v_, kValue);
  }
  inline const Key& key() const { return key_; }
  inline static constexpr uint32_t value_size() { return sizeof(value_t); }
  /// A new record at the tail: nobody else sees it yet.
  inline void Put(value_t& value) {
    value.gen_.store(0, std::memory_order_relaxed);
    std::memcpy(value.d_, v_, kValue);
  }
  /// In place: lock the generation, copy, release it moved on.
  inline bool PutAtomic(value_t& value) {
    uint64_t g = value.gen_.load(std::memory_order_relaxed);
    do {
      if (g & 1) {
        g = value.gen_.load(std::memory_order_relaxed);
        continue;
      }
      if (value.gen_.compare_exchange_weak(g, g + 1, std::memory_order_acquire)) break;
    } while (true);
    std::memcpy(value.d_, v_, kValue);
    value.gen_.store(g + 2, std::memory_order_release);
    return true;
  }

 protected:
  Status DeepCopy_Internal(IAsyncContext*& context_copy) {
    return IAsyncContext::DeepCopy_Internal(*this, context_copy);
  }

 private:
  Key key_;
  uint8_t v_[kValue];
};

/// Read-modify-write as FASTER's one operation (`Rmw`), the operation its
/// own benchmark's second workload is made of: the value as it stood into
/// `out`, and the new bytes in its place.
class RmwContext : public IAsyncContext {
 public:
  typedef Key key_t;
  typedef Value value_t;
  RmwContext(const uint8_t* key, const uint8_t* value, uint8_t* out, int* found)
    : key_{ key }, out_{ out }, found_{ found } {
    std::memcpy(v_, value, kValue);
  }
  RmwContext(const RmwContext& other)
    : key_{ other.key_ }, out_{ other.out_ }, found_{ other.found_ } {
    std::memcpy(v_, other.v_, kValue);
  }
  inline const Key& key() const { return key_; }
  inline static constexpr uint32_t value_size() { return sizeof(value_t); }
  inline static constexpr uint32_t value_size(const value_t&) { return sizeof(value_t); }
  /// No record under the key: nothing to read, and the new bytes are it.
  inline void RmwInitial(value_t& value) {
    value.gen_.store(0, std::memory_order_relaxed);
    std::memcpy(value.d_, v_, kValue);
    *found_ = 0;
  }
  /// The record is in the read-only region, where nobody writes it: read
  /// there, and written as a new record at the tail.
  inline void RmwCopy(const value_t& old_value, value_t& value) {
    std::memcpy(out_, old_value.d_, kValue);
    value.gen_.store(0, std::memory_order_relaxed);
    std::memcpy(value.d_, v_, kValue);
    *found_ = 1;
  }
  /// In the mutable region: read and replaced in place, under the
  /// generation's lock as `PutAtomic` takes it.
  inline bool RmwAtomic(value_t& value) {
    uint64_t g = value.gen_.load(std::memory_order_relaxed);
    do {
      if (g & 1) {
        g = value.gen_.load(std::memory_order_relaxed);
        continue;
      }
      if (value.gen_.compare_exchange_weak(g, g + 1, std::memory_order_acquire)) break;
    } while (true);
    std::memcpy(out_, value.d_, kValue);
    std::memcpy(value.d_, v_, kValue);
    value.gen_.store(g + 2, std::memory_order_release);
    *found_ = 1;
    return true;
  }

 protected:
  Status DeepCopy_Internal(IAsyncContext*& context_copy) {
    return IAsyncContext::DeepCopy_Internal(*this, context_copy);
  }

 private:
  Key key_;
  uint8_t v_[kValue];
  uint8_t* out_;
  int* found_;
};

/// The store, and the checkpoints a recovery of it would name.
class store_t : public FasterKv<Key, Value, disk_t> {
 public:
  using FasterKv<Key, Value, disk_t>::FasterKv;
  /// Whether the index checkpoint is of the version the next checkpoint of
  /// the log takes, so that one of the log alone recovers with it.
  bool index_fresh = false;
  Guid index_token;
  Guid log_token;
};

static constexpr uint64_t kRefreshInterval = 64;
static constexpr uint64_t kCompletePendingInterval = 1600;
static thread_local uint64_t tl_ops = 0;
static thread_local uint64_t tl_serial = 0;

static inline void tick(store_t* s) {
  ++tl_ops;
  if (tl_ops % kRefreshInterval == 0) {
    s->Refresh();
    if (tl_ops % kCompletePendingInterval == 0) s->CompletePending(false);
  }
}

#ifdef FKV_TESTING
/// Whether this thread's next write goes pending and then fails, which no
/// store a test can make in memory does.
static thread_local bool tl_fail_pending = false;
#endif

/// How a write ended that FASTER answered `r`: where that is pending, what
/// its callback leaves in `pending` once it is completed.
static inline Status ended(store_t* s, Status r, const Status& pending) {
#ifdef FKV_TESTING
  if (tl_fail_pending) {
    tl_fail_pending = false;
    const_cast<Status&>(pending) = Status::IOError;
    r = Status::Pending;
  }
#endif
  if (r != Status::Pending) return r;
  s->CompletePending(true);
  return pending;
}

/// FASTER's checkpoint callbacks carry no context, so one checkpoint runs at
/// a time whatever the stores.
static std::mutex g_checkpoint;
static std::atomic<int> g_index_done{ 0 };
static std::atomic<int> g_log_done{ 0 };
static void index_cb(Status result) { g_index_done.store(result == Status::Ok ? 1 : -1); }
static void log_cb(Status result, uint64_t) { g_log_done.store(result == Status::Ok ? 1 : -1); }

extern "C" {

/// A store at `dir` (created if it is not there), with `table_size` hash
/// buckets (a power of two), `log_bytes` of the hybrid log in memory (a
/// multiple of the log's page size) and `mutable_fraction` of those pages
/// updated in place, the rest read-only and copied to the tail on update.
/// With `pre_allocate` every page of the log in memory is allocated and
/// zeroed here (FASTER's own setting); without, the first two are, and each
/// later one by the thread whose write moves the tail on to the page before
/// it. `cache_bytes` more hold FASTER's read cache, the records last read
/// from the device, in pages as the log's; with none it is off, FASTER's
/// default. `huge` asks for its memory on pages of 2 MiB, and has to be what
/// every store that stands was opened with. Null on failure, with
/// `*other_pages` set where that is why and clear where it is not.
void* fkv_open(const char* dir, uint64_t table_size, uint64_t log_bytes,
               double mutable_fraction, int pre_allocate, uint64_t cache_bytes,
               int huge, int* other_pages) {
  std::lock_guard<std::mutex> one{ opening };
  *other_pages = stores_open > 0 && huge_pages.load(std::memory_order_relaxed) != (huge != 0);
  if (*other_pages) return nullptr;
  huge_pages.store(huge != 0, std::memory_order_relaxed);
  try {
    std::string path{ dir };
    if (path.empty() || path.back() != '/') path.push_back('/');
    FASTER::core::ReadCacheConfig cache = FASTER::core::DEFAULT_READ_CACHE_CONFIG;
    if (cache_bytes > 0) {
      // The fewest pages it takes in place, the two a log needs: the rest
      // of a small cache are the read-only ones it needs.
      cache.mem_size = cache_bytes;
      cache.mutable_fraction = 0;
      cache.pre_allocate = false;
      cache.enabled = true;
    }
    auto* s = new store_t{ table_size, log_bytes, path, mutable_fraction, cache,
                           FASTER::core::DEFAULT_HLOG_COMPACTION_CONFIG, pre_allocate != 0 };
    stores_open++;
    return s;
  } catch (...) {
    return nullptr;
  }
}

void fkv_close(void* h) {
  std::lock_guard<std::mutex> one{ opening };
  delete static_cast<store_t*>(h);
  stores_open--;
}

void fkv_start_session(void* h) { static_cast<store_t*>(h)->StartSession(); }

void fkv_stop_session(void* h) {
  auto* s = static_cast<store_t*>(h);
  s->CompletePending(true);
  s->StopSession();
}

/// 0, or -1 if FASTER refused the write, at once or where it went pending.
int fkv_upsert(void* h, const uint8_t* key, const uint8_t* value) {
  auto* s = static_cast<store_t*>(h);
  UpsertContext ctx{ key, value };
  static thread_local Status pending;
  pending = Status::Pending;
  auto cb = [](IAsyncContext* ctxt, Status result) {
    CallbackContext<UpsertContext> context{ ctxt };
    pending = result;
  };
  Status r = ended(s, s->Upsert(ctx, cb, ++tl_serial), pending);
  tick(s);
  return r == Status::Ok ? 0 : -1;
}

/// The value's bytes into `out` (kValue of them): 1, 0 if the key is not
/// there, -1 on an error.
int fkv_read(void* h, const uint8_t* key, uint8_t* out) {
  auto* s = static_cast<store_t*>(h);
  ReadContext ctx{ key, out };
  static thread_local int pending_found;
  pending_found = 0;
  auto cb = [](IAsyncContext* ctxt, Status result) {
    CallbackContext<ReadContext> context{ ctxt };
    pending_found = (result == Status::Ok) ? 1 : (result == Status::NotFound ? 0 : -1);
  };
  Status r = s->Read(ctx, cb, ++tl_serial);
  int got;
  if (r == Status::Ok) {
    got = 1;
  } else if (r == Status::NotFound) {
    got = 0;
  } else if (r == Status::Pending) {
    s->CompletePending(true);
    got = pending_found;
  } else {
    got = -1;
  }
  tick(s);
  return got;
}

/// Read-modify-write: the value as it stood into `out` (kValue bytes) and
/// `value` in its place, as one operation of FASTER's. 1, 0 if the key was
/// not there (it is now, holding `value`), -1 on an error.
int fkv_rmw(void* h, const uint8_t* key, const uint8_t* value, uint8_t* out) {
  auto* s = static_cast<store_t*>(h);
  static thread_local int found;
  static thread_local Status pending;
  found = -1;
  pending = Status::Pending;
  RmwContext ctx{ key, value, out, &found };
  auto cb = [](IAsyncContext* ctxt, Status result) {
    CallbackContext<RmwContext> context{ ctxt };
    pending = result;
  };
  Status r = ended(s, s->Rmw(ctx, cb, ++tl_serial), pending);
  tick(s);
  return r == Status::Ok ? found : -1;
}

/// Waits for the checkpoint `s` has begun: its log, and its index where
/// `with_index`. 0 once each is written, -1 if either failed.
static int checkpointed(store_t* s, bool with_log, bool with_index) {
  while ((with_log && g_log_done.load() == 0) || (with_index && g_index_done.load() == 0)) {
    s->CompletePending(false);
    s->Refresh();
  }
  s->CompletePending(true);
  bool ok = (!with_log || g_log_done.load() == 1) && (!with_index || g_index_done.load() == 1);
  return ok ? 0 : -1;
}

/// An index checkpoint, waited for: once, on the store as opened.
int fkv_checkpoint_index(void* h) {
  auto* s = static_cast<store_t*>(h);
  std::lock_guard<std::mutex> one{ g_checkpoint };
  g_index_done.store(0);
  if (!s->CheckpointIndex(index_cb, s->index_token)) return -1;
  if (checkpointed(s, false, true) != 0) return -1;
  s->index_fresh = true;
  return 0;
}

/// A checkpoint the store recovers to, waited for: of the log alone where
/// the index's is fresh, else of both. 0 once FASTER has written it, -1 if
/// it would not start one or one failed.
int fkv_checkpoint(void* h) {
  auto* s = static_cast<store_t*>(h);
  std::lock_guard<std::mutex> one{ g_checkpoint };
  bool log_only = s->index_fresh;
  s->index_fresh = false;
  g_index_done.store(0);
  g_log_done.store(0);
  if (log_only) {
    if (!s->CheckpointHybridLog(log_cb, s->log_token)) return -1;
  } else {
    if (!s->Checkpoint(index_cb, log_cb, s->log_token)) return -1;
    s->index_token = s->log_token;
  }
  return checkpointed(s, true, !log_only);
}

#ifdef FKV_TESTING
/// This thread's next write goes pending and then fails.
void fkv_fail_pending() { tl_fail_pending = true; }
#endif

/// The tokens of the last checkpoint `fkv_checkpoint` took, as text of 37
/// bytes each, the index's and the log's.
void fkv_tokens(void* h, char* index, char* log) {
  auto* s = static_cast<store_t*>(h);
  std::memcpy(index, s->index_token.ToString().c_str(), 37);
  std::memcpy(log, s->log_token.ToString().c_str(), 37);
}

/// A store just opened over a closed one's directory, recovered to the
/// checkpoint those tokens name, before a session is begun on it: 0, or
/// FASTER's status.
int fkv_recover(void* h, const char* index, const char* log) {
  auto* s = static_cast<store_t*>(h);
  uint32_t version;
  std::vector<Guid> sessions;
  return static_cast<int>(s->Recover(Guid::Parse(index), Guid::Parse(log), version, sessions));
}

}  // extern "C"
