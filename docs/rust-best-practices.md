# Systems-Rust Best Practices

Actionable codegen, layout, allocation, algorithm, concurrency, I/O, and `unsafe` provenance rules referenced from [`AGENTS.md`](../AGENTS.md), companion to the per-subsystem invariants in [`docs/memory.md`](memory.md). Apply these patterns across crates, examples, and platform backends while preserving native and `wasm32` parity.

## 1. Compile Speed, Codegen & Binary Size

- **De-monomorphize polymorphic public APIs (`momo` split):** Generic functions (`impl Into<String>`, `AsRef<Path>`, non-hot `impl Fn`) serialize MIR and compile separately in every downstream crate and codegen unit (multiplying across the product of distinct type combinations instantiated). Keep a 3-instruction `#[inline]` generic wrapper that converts inputs and immediately delegates to a private non-generic `fn *_inner(...)`. Skip 1–2 line field setters and hot per-pixel/glyph closures; conversely, put `#[inline]` on hot non-generic cross-crate boundary helpers (since Rust 1.75 `rustc` auto-inlines tiny MIR leaves cross-crate, so reserve explicit `#[inline]` for hot boundary helpers above that threshold).
- **Erase chunk-buffered sinks and cold visitors (`&mut dyn Write` / `Read` / `FnMut`):** Wire framers, archive unpackers, and tree walkers generic over `(R, W, T)` multiply codegen (`|R| x |W| x |T|`) and un-stripped DWARF debuginfo across every concrete stream/model pair. Delegate `W: io::Write` / `R: io::Read` entrypoints to `&mut dyn io::Write`, `&mut dyn io::Read`, or `&mut dyn FnMut` once work is chunk-buffered (`>= 64 B` frames or `BufReader`/`BufWriter`)—never call unbuffered 1-byte `dyn Read::read` in a tight loop.
- **Outline slow paths (`#[cold] #[inline(never)]`) and restrain `#[inline(always)]`:** Inlining `< 1–5%` slow paths (cache misses, atlas/table growth, lazy init, diagnostic/error formatting) forces LLVM to allocate callee-saved registers (`r12..r15`) and stack-spill slots across the union of fast and slow paths on *every* fast-path call. Move rare branches into `#[cold] #[inline(never)]` helpers so the fast path stays spill-free. Never add `#[inline(always)]` to large or generic bodies without assembly and benchmark proof.
- **Bound `async` `Future` frame sizes (`Box::pin`):** Every `async fn` compiles to a state-machine `enum` holding live locals across `.await` plus child `Future`s inline by value. Scope stack scratch arrays inside synchronous `{ ... }` blocks before `.await` (or use a `24 B` `Vec`), and wrap large (`> 512 B`) cold sub-futures in concrete `Box::pin(fut)` (`8 B` pointer on 64-bit; `16 B` for `Pin<Box<dyn Future>>`) so outer `Future`s stay near LLVM's `128 B` inline-move threshold while preserving `Send` on native executors and `!Send` compatibility on `wasm32`.
- **Blame the caller with `#[track_caller]`:** Annotate `ops::Index` / `IndexMut`, typed arena/slot getters, and invariant-unwrap helpers with `#[track_caller]` so precondition panics report the caller's `file:line` with zero happy-path branch or allocation cost.

```rust
// BEFORE: Monomorphized per (I, L, W) across crates; rare error branch spills caller registers.
pub fn write_entry<W: std::io::Write>(
    out: &mut W,
    id: impl Into<String>,
    label: impl AsRef<str>,
) -> std::io::Result<()> {
    let id = id.into();
    if label.as_ref().is_empty() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("empty: {id}")));
    }
    out.write_all(id.as_bytes())?;
    out.write_all(label.as_ref().as_bytes())
}

// AFTER: Thin #[inline] wrapper -> 1 compiled body over &mut dyn Write + outlined cold failure.
#[inline]
pub fn write_entry<W: std::io::Write>(
    out: &mut W,
    id: impl Into<String>,
    label: impl AsRef<str>,
) -> std::io::Result<()> {
    write_entry_inner(out, id.into(), label.as_ref())
}

fn write_entry_inner(out: &mut dyn std::io::Write, id: String, label: &str) -> std::io::Result<()> {
    if label.is_empty() {
        return Err(empty_label_error_cold(&id));
    }
    out.write_all(id.as_bytes())?;
    out.write_all(label.as_bytes())
}

#[cold]
#[inline(never)]
fn empty_label_error_cold(id: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("empty: {id}"))
}

// Box::pin cold multi-KB sub-futures + #[track_caller] on arena indexing:
pub async fn poll_turn(cx: &mut TurnCx) -> Result<(), TurnError> {
    if cx.needs_reauth() {
        Box::pin(cx.refresh_credentials_cold()).await?; // 8 B pointer arm (16 B for dyn Future) vs multi-KB inline Future
    }
    cx.next_delta().await
}

impl<T> std::ops::Index<SlotId> for Arena<T> {
    type Output = T;
    #[inline]
    #[track_caller]
    fn index(&self, id: SlotId) -> &Self::Output {
        self.slots.get(id.index()).expect("invalid SlotId")
    }
}
```

## 2. Memory Layout, Ownership & Allocations

- **Box cold `*Error` ABIs and skewed `enum` tails with 64-bit `size_of` locks:** One fat failure variant (`PathBuf` + `String`) infects every `Result<T, E>` up the call tree, pushing x86-64 System V returns past the `<= 16 B` register ABI into stack `sret` memory, while types `> 128 B` degrade moves into `memcpy` calls. Wrap rich errors in an `8 B` `struct MyError(Box<MyErrorInner>)` with `#[cold] #[inline(never)]` constructors (use small `Copy` error enums instead when failures fire `> 10k/s` as normal control flow). Box outsized `enum` / `Cold<T>` tails, avoid `#[repr(C)]` padding unless FFI-mandated, write iterative `Drop` loops on deep pointer-linked lists/trees, and guard layouts with `#[cfg(target_pointer_width = "64")] const _: () = assert!(size_of::<T>() <= ...);` so 32-bit `wasm32` builds cleanly (for example `El == 192` in `crates/rune/src/el.rs`, `Node == 160` in `crates/rune-runtime/src/runtime/types.rs`, `TextSpec == 112` in `crates/rune-el/src/el/text_spec.rs`). Only types with no pointer-sized fields lock without the `cfg` gate, such as the `#[repr(C)]` GPU ABI records `Instance == 128` (`crates/rune-paint/src/instance.rs`) and `GlyphQuad == 56` (`crates/rune-runtime-paint/src/runtime/paint/quads.rs`). Keep cold tails in `rune_core::Cold<T>` (`crates/rune-core/src/cold.rs`) and clear them through `get_mut_if_some()` so an absent block never allocates.
- **Freeze immutable tails into single-allocation DSTs (`Box<str>`, `Box<[T]>`, `Arc<str>`, `Arc<[T]>`):** Frozen `String` and `Vec<T>` fields waste `8 B` of `cap` inline (`24 B -> 16 B`) plus up to 50% capacity slack. `Arc<String>`, `Arc<Vec<T>>`, `Rc<String>`, `Box<String>`, and `Box<Vec<T>>` pay **two** heap allocations and two pointer hops. Freeze owned immutable data into `Box<str>` / `Box<[T]>` (allocate large buffers via `vec![0; n].into_boxed_slice()`, never stack-first `Box::new([0; LARGE])`) and shared data into `Arc<str>` / `Arc<[T]>` / `Rc<str>`—checking `size_of` locks before widening an `8 B` thin `Arc<Vec<T>>` to a `16 B` fat `Arc<[T]>` and preserving thin pointers where C FFI / thin-pointer ABIs require a thin pointer.
- **Reuse workhorse buffers (`clone_from` / `clone_into` + `shrink_to` hysteresis):** `dst = src.clone()` allocates a fresh buffer and drops `dst`'s warmed allocation; `dst.clone_from(src)` and `src_str.clone_into(&mut dst)` reuse existing capacity in place (`0` allocations). Pair long-lived workhorse buffers with `shrink_to` hysteresis on active/rest sweeps so transient multi-MB spikes are released.
- **Steal ownership (`std::mem::take`) and split disjoint field borrows:** Move owned buffers across `&mut self` transitions with `std::mem::take` / `std::mem::replace` (or `std::mem::swap(&mut self.buf, &mut scratch)` in hot frame loops to keep capacity warm) instead of `.clone()` + `.clear()`. Pass disjoint struct fields (`Self::emit(&self.catalog, &mut self.out)`) or sub-view structs rather than cloning collections to satisfy whole-`&mut self` borrows.
- **Niche-pack optional arena indices (`Option<NonZero*>`):** On 64-bit targets, `Option<usize>` is `16 B` (`7 B` dead padding). Wrap `index + 1` in `#[repr(transparent)] pub struct NodeId(NonZeroU32)` (checked via `u32::try_from`) so `Option<NodeId>` packs into `4 B` (`4x` smaller).
- **Pre-size, compact in place, and banish `Vec::remove(0)`:** Pre-size known capacities with `Vec::with_capacity` (use fallible `try_reserve_exact` with checked integer math on untrusted wire counts). Compact owned vectors via `Vec::retain`, stream into `.extend(...)` / `.extend_from_slice(...)`, and reorder with `slice::rotate_{left,right}` instead of `.filter().collect::<Vec<_>>()`. Use `Vec::swap_remove` **only** when element order is unobservable, keep `SmallVec<[T; N]>` under `128 B`, and replace `O(N)` FIFO `Vec::remove(0)` shifts with `VecDeque::pop_front` (or head-offset compaction).
- **Make fallbacks lazy (`_else` combinators):** Arguments to `unwrap_or`, `ok_or`, `or`, and `map_or` evaluate eagerly even on `Some`/`Ok`; always use `unwrap_or_else`, `ok_or_else`, `or_else`, and `map_or_else` when fallbacks allocate, format, or scan.

```rust
// BEFORE: 80 B error infects Result ABI; double-indirection Arc<Vec<T>>; Option<usize> == 16 B.
pub enum BadError { Io { path: String, detail: String }, Eof }
pub struct BadNode { pub parent: Option<usize>, pub mips: std::sync::Arc<Vec<u8>> }

// AFTER: 8 B boxed error + 4 B niche handle + single-allocation DSTs:
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct NodeId(std::num::NonZeroU32); // Option<NodeId> == 4 B

pub struct DecodeError(Box<DecodeErrorInner>);
enum DecodeErrorInner { Io { path: Box<str>, detail: Box<str> }, Eof }

pub struct FrozenNode {
    pub parent: Option<NodeId>,
    pub label: Box<str>,             // 16 B, 0 capacity slack
    pub mips: std::sync::Arc<[u8]>,  // 16 B, 1 contiguous allocation
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Result<u64, DecodeError>>() == 16);

// Reuse warmed capacity via clone_into / clone_from + bounded shrink_to hysteresis:
pub fn snapshot_input(saved: &mut String, current: &str) {
    current.clone_into(saved); // or `dst_vec.clone_from(src_vec)` for Vec<T> / BTreeMap
    if saved.capacity() > 64 * 1024 && saved.len() < 8 * 1024 {
        saved.shrink_to(16 * 1024);
    }
}
```

## 3. Strings, UTF-8, Formatting & Serde

- **Bypass `format!` in hot paths and use `Display` adapters (`write!(...).ok()`):** `format!` allocates a heap `String` and dispatches dynamically through `core::fmt::write`. Push slices and stack-formatted numbers directly into a pre-sized `String`, and key lookup tables on tuples `(ServerId, TabId)` rather than `format!("{a}:{b}")`. Replace `.map(...).collect::<Vec<_>>().join(sep)` (`N + 2` allocations) with a zero-alloc `Display` adapter struct or a single-buffer prefix loop (`if i > 0 { out.push_str(sep); }`). When formatting into an infallible `String`, write `write!(out, ...).ok();`—never `let _ = write!(...)`, which violates `let_underscore_must_use`.
- **Add `is_ascii()` byte fast paths and `eq_ignore_ascii_case` (preserving Unicode parity):** UTF-8 is self-synchronizing: ASCII bytes (`0x00..=0x7F`) never appear inside multi-byte codepoints. Match ASCII prefixes, suffixes, and substrings directly on `s.as_bytes()` (`eq_ignore_ascii_case`, `.windows(n)`) in zero allocations instead of `s.to_ascii_lowercase()`. Gate `.chars().count()`, UTF-16 offset conversion, and Unicode case folding behind `if s.is_ascii()` fast paths while preserving Unicode fallback parity for non-ASCII text (such as Greek final `ς` and German `ß`; note that `std`'s `to_lowercase()` is locale-independent, so Turkish `İ`/`ı` collation requires an explicit locale branch that an ASCII fast path must not bypass).
- **Collapse chained `.replace().replace()` into single-scan `Cow<'_, str>`:** Chained `s.replace("\r\n", "\n").replace('\r', "\n")` allocates two `String`s unconditionally—even on clean `\n` inputs and even inside `Cow::Owned`. Pre-scan bytes once (`!s.as_bytes().contains(&b'\r')`) to return `Cow::Borrowed(s)` in zero allocations on the common path, and rewrite all targets in one single-allocation pass when present.
- **Use `split_once` and lazy iterators over `.split().collect::<Vec<_>>()`:** Parse bounded segments with `split_once`, `rsplit_once`, `strip_prefix`, and `strip_suffix`, and scan contiguous byte buffers before resolving line bounds around hits rather than materializing per-line `Vec<&str>` slices.
- **Stream Serde (`serde_json::to_writer` + `BufWriter`) and deserialize `&Value` directly:** Stream JSON directly to `BufWriter` (with explicit `.flush()?`) or a cleared reusable `Vec<u8>` via `serde_json::to_writer` instead of throwaway `to_string`/`to_vec` buffers. Avoid intermediate `serde_json::Value` DOM trees via typed projection structs or `&RawValue`; when a `Value` already exists, call `T::deserialize(&val)` instead of `serde_json::from_value(val.clone())`. Annotate transient wire `Cow<'de, str>` fields with `#[serde(borrow)]` (derived `Deserialize` allocates `Cow::Owned` without it), without borrowing into long-lived structs that would pin large response buffers.

```rust
use std::{borrow::Cow, fmt::{self, Write as _}, io::Write as _};
use serde::{Deserialize, Serialize};

// Zero-alloc Display adapter + write!(...).ok() + ASCII byte suffix match:
pub struct CsvQuoted<'a, S>(pub &'a [S]);
impl<S: AsRef<str>> fmt::Display for CsvQuoted<'_, S> {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, s) in self.0.iter().enumerate() {
            if i > 0 { f.write_str(",")?; }
            f.write_str("\"")?;
            f.write_str(s.as_ref())?;
            f.write_str("\"")?;
        }
        Ok(())
    }
}

#[inline]
pub fn is_json_mime(mime: &str) -> bool {
    mime.eq_ignore_ascii_case("application/json")
        || (mime.len() >= 5 && mime.as_bytes()[mime.len() - 5..].eq_ignore_ascii_case(b"+json"))
}

pub fn append_csv(out: &mut String, items: &[&str]) {
    write!(out, "{}", CsvQuoted(items)).ok(); // never `let _ = write!(...)`
}

// Single-scan Cow<'_, str> replacing s.replace("\r\n", "\n").replace('\r', "\n"):
pub fn normalize_newlines(s: &str) -> Cow<'_, str> {
    let Some(first) = s.as_bytes().iter().position(|&b| b == b'\r') else {
        return Cow::Borrowed(s);
    };
    let (bytes, mut out, mut i) = (s.as_bytes(), String::with_capacity(s.len()), first);
    out.push_str(&s[..first]);
    while i < bytes.len() {
        if bytes[i] == b'\r' {
            out.push('\n');
            i += if bytes.get(i + 1) == Some(&b'\n') { 2 } else { 1 };
        } else {
            let start = i;
            while i < bytes.len() && bytes[i] != b'\r' { i += 1; }
            out.push_str(&s[start..i]);
        }
    }
    Cow::Owned(out)
}

// Streaming serde_json::to_writer + explicit #[serde(borrow)] + direct T::deserialize(&val):
#[derive(Deserialize)]
struct WireFrame<'a> {
    #[serde(borrow)]
    event: Cow<'a, str>,
}

pub fn write_json_file<T: Serialize>(path: &std::path::Path, msg: &T) -> std::io::Result<()> {
    let mut out = std::io::BufWriter::new(std::fs::File::create(path)?);
    serde_json::to_writer(&mut out, msg)?;
    out.flush() // never rely on Drop to surface flush errors
}

pub fn decode_pref<T: for<'de> Deserialize<'de>>(val: &serde_json::Value) -> Option<T> {
    T::deserialize(val).ok() // 0 DOM clones (replaces serde_json::from_value(val.clone()))
}
```

## 4. Algorithms, Bounds Checks & Micro-Optimization

- **Eliminate inner bounds checks safely (dominating slices & `chunks_exact`):** Indexing `buf[i * 4 + c]` inside loops emits per-iteration `panic_bounds_check` branches that block AVX2/NEON auto-vectorization and bloat `wasm32` panic tables. Rebind dominating slices once before the loop (`let bytes = &mut buf[..pixels * 4];`) and iterate via `chunks_exact_mut(4)` (handling `.remainder()` if needed) or `.zip(...)` for zero-check SIMD codegen with zero `unsafe`. Initialize small stack arrays with `[0; N]` (LLVM Dead Store Elimination deletes overwritten zeroes; skip `MaybeUninit`).
- **Drain channels in bounded batches and push `if`s up:** Popping one `try_recv()` item per tick multiplies state transitions and layout invalidations under burst load, whereas an uncapped `while let Ok` loop can starve a 120–180 Hz UI frame loop. Drain up to `MAX_BATCH_PER_TICK` into a reusable buffer, prioritize control events, drop superseded state, and coalesce deltas into one commit. Hoist loop-invariant `if`/`match` branches above `for` loops so inner loops vectorize cleanly.
- **Use `FxHashMap` on trusted internal keys, single-probe `Entry`, and 1-slot front-caches:** `rustc_hash::FxHashMap` (v2) hashes small integer, handle, and interned keys in ~3 instructions vs multi-round `SipHash 1-3` (use a flat `Vec` indexed by typed `u32` handles when keys are dense `0..N`). **Never** use `FxHashMap` on untrusted external network/JSON keys (HashDoS). Collapse `contains_key` + `insert` double-probes into `.entry(k).or_insert_with(...)` (for hit-heavy `&str` lookups, check `get_mut(k)` before allocating `k.to_owned()`), and add a 1-slot `Option<(K, V)>` front-cache ahead of bursty repeated-key lookups.
- **Use zero-alloc `sort_unstable*` and `O(N)` `select_nth_unstable*` strictly on total-order keys:** Stable `slice::sort*` allocates an `O(N)` heap scratch buffer; `sort_unstable*` sorts in place with `0` allocations, and `select_nth_unstable_by(k - 1, ...)` + `truncate(k)` + `sort_unstable_by` selects top-`K` items in `O(N + K log K)` (always guard `k == 0` and `items.len() > k`). Switch **only** when keys are unique or explicitly tie-broken for a deterministic total order—keep stable `sort*` wherever equal-key input order affects visual stacking or semantics. Use `f32::total_cmp` on floats, and avoid allocating inside `sort_by_key` (compare bytes directly or use `sort_by_cached_key`).
- **Replace `powi(2)`/`powf(2.0)` with `x * x` and byte branch chains with `[u8; 256]` LUTs:** Optimized LLVM folds `x.powi(2)` and `x.powf(2.0)` into `fmul`, but binding `let t = expr; t * t` is clearer and avoids `libm` calls in debug and non-fast-math builds. Gate `f32::mul_add` on `aarch64` or `target_feature = "fma"` (baseline x86-64 falls back to slow software `fmaf`), and only replace `x.max(lo).min(hi)` with `x.clamp(lo, hi)` when `lo <= hi` is guaranteed (`clamp` panics if `lo > hi`). Replace multi-branch byte predicates with `const LUT: [bool; 256]` (`LUT[b as usize]` has `0` bounds checks and `0` branches), and use `u64` SWAR word scans across both native 64-bit and `wasm32`.
- **Hoist static tables to `.rodata` and immutable probes to `LazyLock` / `OnceLock`:** Replace per-call `HashSet::from([...])` literals with `const` `matches!` or sorted `.rodata` arrays. Cache immutable launch-time `std::env::var_os` flags and compiled automatons in `LazyLock` / `OnceLock`—**never** cache environment variables that tests or runtime code mutate.

```rust
const TOKEN_LUT: [bool; 256] = {
    let (mut lut, mut i) = ([false; 256], 0);
    while i < 256 {
        let b = i as u8;
        lut[i] = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/');
        i += 1;
    }
    lut
};

#[inline]
pub const fn is_token_byte(b: u8) -> bool { TOKEN_LUT[b as usize] } // 0 bounds checks, 0 branches

#[inline]
pub fn dist2(dx: f32, dy: f32) -> f32 { dx * dx + dy * dy } // replaces dx.powi(2) + dy.powi(2)

pub fn bgra_to_rgba(buf: &mut [u8], pixels: usize) {
    for px in buf[..pixels * 4].chunks_exact_mut(4) { px.swap(0, 2); }
}

pub fn keep_top_k<T>(items: &mut Vec<T>, k: usize, mut cmp: impl FnMut(&T, &T) -> std::cmp::Ordering) {
    if k == 0 { items.clear(); return; }
    if items.len() > k {
        items.select_nth_unstable_by(k - 1, &mut cmp);
        items.truncate(k);
    }
    items.sort_unstable_by(cmp);
}

pub fn trace_enabled() -> bool {
    static ON: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        std::env::var_os("RUNE_TRACE").is_some_and(|v| !v.is_empty() && v != "0")
    });
    *ON // never use LazyLock for test-mutated env vars
}
```

## 5. Concurrency, Lock Scope & Filesystem I/O

- **Lift `.lock()` / `.read()` / `.write()` out of `if let`, `while let`, and `match` headers:** Unnamed lock guards in `match state.lock()...`, `if let Some(cb) = slot.lock()...take()`, or `while let` headers stay locked across `match` arms, `if let` then-blocks, and `while let` bodies (even in Rust 2024, which only drops `if let` scrutinee temporaries earlier before `else`), self-deadlocking if `cb()` or an arm re-enters the lock. Bind extracted data in a standalone `let taken = ...;` statement first so the guard drops at `;`.
- **Defer heavy `Drop`s, allocations, and I/O outside locks:** Assigning `*guard = rebuilt_map` or running file/process I/O under a lock stalls contenders across allocator `free()` cascades and syscalls. Swap state in `O(1)` (`let retired = std::mem::replace(&mut *guard, rebuilt); drop(guard); drop(retired);`), allocate worker `Box`es before locking, prefer `Atomic*` (or single-thread `Cell`/`RefCell`) over `RwLock` for 1-word hooks/flags, always guard `Condvar::wait` with `while !ready(&guard)` (`wait_while`), and omit value-like `Clone` on stateful `Arc<Mutex<T>>` handles.
- **Isolate hot atomics (`#[repr(align(64))]`) and use TTAS + Reserve-First / PPYP unwind guards:** Use OS-parked `std::sync::Mutex` in general code (userspace spinlocks suffer preemption priority inversion). In low-level allocator/profiler hooks where OS locks are forbidden, use a Test-and-Test-and-Set (TTAS) `Relaxed` spin-read loop with an unwind-safe RAII drop guard and isolate contended atomics onto dedicated cache lines via `#[repr(align(64))]`. Split multi-structure mutations into **Reserve-First** phases (Phase 1 fallible `try_reserve`/validation with zero state mutation; Phase 2 infallible commit), and set safe `Vec::set_len` prefixes *before* moving elements in `unsafe` compaction (**PPYP** — "Pre-Pooping Your Pants" panic-unwind and leak safety) so panics or leaked guards never double-free.
- **Use single-syscall FS I/O and `DirEntry::file_type()` with symlink/FIFO safety:** Skip TOCTOU `exists()` / `is_file()` pre-checks; open directly (`create_new(true)` for exclusive writes) and match `io::ErrorKind`. When opening untrusted local files without a pre-open `lstat`, pass `O_NOFOLLOW | O_NONBLOCK` on Unix (guarding the final path component against symlinks and preventing hangs on attacker-planted FIFOs; walk ancestor components separately if parent directories are untrusted) and `FILE_FLAG_OPEN_REPARSE_POINT` (`0x0020_0000`) on Windows, verify `file.metadata()?.file_type().is_file()` (note that rejecting all `FILE_ATTRIBUTE_REPARSE_POINT` `0x0400` attributes also rejects cloud-synced placeholders and NTFS deduplicated files, so restrict blanket `0x0400` rejection to local caches/bundles or inspect the reparse tag for user workspace files), and cap reads via `file.take(limit + 1)`. In `fs::read_dir` loops, inspect `entry.file_type()` (`0` extra `stat` syscalls; fall back to `entry.path().is_dir()` only when `ft.is_symlink()` traversal is desired). Reuse one `String` with `BufRead::read_line` (trimming `\r`/`\n`), wrap multi-write sinks in `BufWriter` with explicit `.flush()?`, pass caller-owned `&mut [u8]` scratch buffers (or `<= 8 KiB` stack arrays), and use lock-free `FileExt::read_at` / `seek_read` over `&File` (looping on short reads and never mixing Windows `seek_read` with cursor `Read::read` on the same handle).

```rust
#[repr(align(64))]
pub struct CacheLineAtomic(pub std::sync::atomic::AtomicU64); // prevents false sharing

// 1. Standalone `let` drops MutexGuard at `;`; retired collection drops unlocked:
pub fn fire_and_swap(
    slot: &std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
    cache: &std::sync::Mutex<Vec<String>>,
    next: Vec<String>,
) {
    let cb = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(cb) = cb { cb(); } // unlocked across re-entrant callback

    let retired = std::mem::replace(&mut *cache.lock().unwrap_or_else(|e| e.into_inner()), next);
    drop(retired); // allocator free() cascade runs outside the critical section
}

// 2. Single-open anti-TOCTOU regular-file guard (rejects symlinks, reparse points, and FIFOs):
pub fn open_regular_untrusted(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut opts, libc::O_NOFOLLOW | libc::O_NONBLOCK);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::custom_flags(&mut opts, 0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    let file = opts.open(path)?;
    let meta = file.metadata()?;
    #[cfg(windows)]
    if std::os::windows::fs::MetadataExt::file_attributes(&meta) & 0x0400 != 0 {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "reparse point rejected"));
    }
    if !meta.file_type().is_file() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a regular file"));
    }
    Ok(file)
}
```

## 6. Unsafe & Strict Provenance

- **Enforce Strict Provenance (`.addr()`, `with_addr`, `without_provenance*`, `with_exposed_provenance*`, `ptr::from_ref`/`from_mut`):** Rust executes on an Abstract Machine where pointers carry provenance tags (checked under proposed aliasing models such as Stacked Borrows and Tree Borrows in Miri). Never write `ptr as usize` (exposes provenance globally, pessimizing LLVM alias analysis) or `addr as *mut T` (guesses provenance). Read addresses with `ptr.addr()`, adjust tagged/offset pointers with `ptr.with_addr(...)` / `ptr.map_addr(...)` / `ptr.wrapping_byte_add(...)`, represent OS integer handles/sentinels with `ptr::without_provenance_mut(id)`, confine `expose_provenance` / `with_exposed_provenance*` to opaque C FFI integer round-trips, and convert references with type-safe `ptr::from_ref` / `ptr::from_mut`.
- **Project places with `&raw const` / `&raw mut` (zero transient invalid references):** Merely forming `&T` or `&mut T`—even if never read—asserts alignment, initialization, valid bit-patterns, and exclusive `&mut` aliasing to LLVM. Project fields on `MaybeUninit<T>`, variable-length Win32 structs, or concurrently accessed ObjC/UIKit ivars via `&raw const (*ptr).field` and `&raw mut (*ptr).field`. Keep lifetime-erased closure/job pointers in raw-pointer land without forging `&'static T`, bind raw-pointer output lifetimes to an `&'a Owner` input, and guard ZSTs (`size_of::<T>() == 0`) in custom arenas/iterators.
- **Pass full-slice pointers to FFI (never `&slice[i]` or uninitialized `&mut [T]`):** Passing `ptr::from_ref(&slice[offset])` to a multi-byte C/Metal/audio transfer narrows pointer provenance under Stacked/Tree Borrows aliasing models to **1 element**, causing UB when FFI reads past element `offset`; always pass `slice[offset..].as_ptr()` (or `slice.as_ptr().add(offset)`). Never construct `&mut [T]` over uninitialized or unaligned device/WASAPI buffers—validate alignment, non-null, and overflow/`isize::MAX`-checked byte counts, then `ptr::copy_nonoverlapping` from initialized storage under an RAII release guard.
- **Keep Win32 `lParam` buffers raw (`scripts/check-win32-lparam-casts.mjs`):** A window procedure turns an OS-supplied `lParam` into a pointer with `ptr::with_exposed_provenance{,_mut}::<T>(lparam as usize)` and reads or writes the buffer by raw place copies, never a `&T` / `&mut T` that could still be live when `DefSubclassProc` forwards the message to a procedure that writes it (`crates/rune-host/src/platform/win32/nccalcsize.rs`, `crates/rune-host/src/platform/win32/minmaxinfo.rs`). The input method's `WM_IME_REQUEST` buffers (`RECONVERTSTRING`, `IMECHARPOSITION`) in `crates/rune-host/src/platform/ime/windows.rs` follow the same rule. The `win32-lparam-casts` job in `.github/workflows/check.yml` runs `node scripts/check-win32-lparam-casts.mjs` (no Rust toolchain) and fails on `lparam as *mut T` / `as *const T` and `&*lparam` / `&mut *(lparam ...)` in the production `.rs` files of `crates/rune/src/platform/win32/`, `crates/rune/src/window/win32/` and `crates/rune/src/platform/ime/` (57 files today), which together hold every Win32 `lParam` pointer cast in `crates/rune/src/`. Each run first checks the rule against built-in samples (`--self-test` runs only those). Matches in `tests.rs`, `*_tests.rs` and `tests/` files print as notes and do not fail; there is no allow-list. It is a lexical coding-convention check, not an alias-safety proof: renamed locals, other parameter names and references built later from a raw pointer pass it.
- **Read byte streams with `read_unaligned`:** Never cast unaligned `*const u8` buffers to `&Header`; use `ptr.cast::<T>().read_unaligned()` (or safe `from_le_bytes` / `bytemuck` aligned copies).
- **Prefer typed `objc2` bindings over raw `msg_send!`:** On macOS and iOS, use verified typed `objc2` / `objc2-foundation` / `objc2-app-kit` APIs (`Retained<T>`, `MainThreadMarker`, `Ivar::load_ptr`) rather than raw `msg_send!` macros so selector signatures are checked at compile time and remaining `unsafe` blocks carry narrow `// SAFETY:` invariants. `crates/rune-host/src/platform/macos/launch.rs` uses only typed `objc2` sends, with zero raw `msg_send!`. Never introduce `unsafe` into crates guarded by `#![forbid(unsafe_code)]`.

```rust
use std::{mem::MaybeUninit, ptr};

#[repr(C)]
#[derive(Copy, Clone)]
pub struct WireHeader { pub magic: u32, pub byte_len: u32 }

pub fn stage_region(raw_stream: &[u8], texels: &[u8], offset: usize, len: usize) -> (*const u8, *mut ()) {
    assert!(raw_stream.len() >= size_of::<WireHeader>());
    // 1. Unaligned read from byte stream (never `&*(raw_stream.as_ptr().cast::<WireHeader>())`):
    // SAFETY: `assert!` above guarantees `raw_stream` has `>= size_of::<WireHeader>()` initialized
    // bytes, `read_unaligned` allows any alignment, and `WireHeader` consists of all-bit-valid `u32` fields.
    let _hdr = unsafe { raw_stream.as_ptr().cast::<WireHeader>().read_unaligned() };

    // 2. Raw place projection on MaybeUninit without creating a transient `&mut`:
    let mut out = MaybeUninit::<WireHeader>::uninit();
    // SAFETY: `out.as_mut_ptr()` points to a live stack `WireHeader` slot; `&raw mut` projects
    // aligned `u32` field pointers without forming references to uninitialized memory.
    unsafe {
        (&raw mut (*out.as_mut_ptr()).magic).write(0x5255_4E45);
        (&raw mut (*out.as_mut_ptr()).byte_len).write(len as u32);
    }

    // 3. Full-slice provenance for bulk FFI reads (NEVER `ptr::from_ref(&texels[offset])`!):
    let region_ptr = texels[offset..offset + len].as_ptr();
    let _diagnostic_addr = region_ptr.addr(); // pure address read, 0 provenance exposure
    let sentinel_handle = ptr::without_provenance_mut::<()>(1);
    (region_ptr, sentinel_handle)
}
```
