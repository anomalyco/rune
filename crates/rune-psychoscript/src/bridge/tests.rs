//! Deterministic unit tests for bounded [`Key`] interning caps and lock-poison safety.

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};

use super::{
    HostCtx, InternCap, Key, KeyPool, MAX_INTERNED_BYTES, MAX_INTERNED_KEYS,
    MAX_PANIC_KEY_PREVIEW_BYTES, Session, Val, format_key_preview, key_pool_retained_bytes, keys,
};

fn alloc_static(
    names: &'static [&'static str],
    allocs: &AtomicUsize,
    name: &str,
) -> &'static str {
    allocs.fetch_add(1, Ordering::Relaxed);
    names
        .iter()
        .copied()
        .find(|&candidate| candidate == name)
        .unwrap_or_else(|| panic!("unexpected test key allocation: {name:?}"))
}

fn panic_message(payload: Box<dyn Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else {
        String::new()
    }
}

#[test]
fn key_pool_deduplicates_without_reallocating() {
    const NAMES: &[&str] = &["alpha", "beta"];
    let pool = KeyPool::new(4, 64);
    let allocs = AtomicUsize::new(0);

    assert_eq!(pool.lookup("alpha"), None);

    let first_input = String::from("alpha");
    let k1 = pool
        .try_intern_with(&first_input, |s| alloc_static(NAMES, &allocs, s))
        .expect("intern alpha");
    assert_eq!(k1.as_str(), "alpha");
    assert_eq!(pool.lookup("alpha"), Some(k1));
    assert_eq!(allocs.load(Ordering::Relaxed), 1);

    let second_input = String::from("alpha");
    let k2 = pool
        .try_intern_with(&second_input, |s| alloc_static(NAMES, &allocs, s))
        .expect("re-intern alpha");
    assert_eq!(k1, k2);
    assert_eq!(k1.as_str().as_ptr(), k2.as_str().as_ptr());
    assert_eq!(allocs.load(Ordering::Relaxed), 1);
}

#[test]
fn key_pool_enforces_entry_cap_and_allows_existing_keys() {
    const NAMES: &[&str] = &["k0", "k1", "k2"];
    let pool = KeyPool::new(3, 1024);
    let allocs = AtomicUsize::new(0);

    for &name in NAMES {
        let owned = String::from(name);
        let key = pool
            .try_intern_with(&owned, |s| alloc_static(NAMES, &allocs, s))
            .expect("intern below entry cap");
        assert_eq!(key.as_str(), name);
    }
    assert_eq!(allocs.load(Ordering::Relaxed), 3);

    // Reject both non-empty and empty unseen keys once the entry cap is full without allocating.
    assert_eq!(
        pool.try_intern_with("k3", |s| alloc_static(&[], &allocs, s)),
        Err(InternCap::Keys)
    );
    assert_eq!(
        pool.try_intern_with("", |s| alloc_static(&[], &allocs, s)),
        Err(InternCap::Keys)
    );
    assert_eq!(allocs.load(Ordering::Relaxed), 3);
    assert_eq!(pool.lookup("k3"), None);

    // Already-interned keys remain accessible via both fallible and panicking paths when full.
    for &name in NAMES {
        let owned = String::from(name);
        let k_try = pool
            .try_intern_with(&owned, |s| alloc_static(&[], &allocs, s))
            .expect("existing key stays interned");
        let k_panicking = pool.intern_with(&owned, |s| alloc_static(&[], &allocs, s));
        assert_eq!(k_try.as_str(), name);
        assert_eq!(k_panicking, k_try);
    }
    assert_eq!(allocs.load(Ordering::Relaxed), 3);

    let read = pool.table.read().expect("read lock");
    assert_eq!(read.set.len(), 3);
    assert_eq!(read.bytes, 6);
}

#[test]
fn key_pool_zero_caps_reject_without_allocating() {
    const EMPTY: &[&str] = &[""];
    let allocs = AtomicUsize::new(0);

    let zero_keys = KeyPool::new(0, 64);
    assert_eq!(
        zero_keys.try_intern_with("first", |s| alloc_static(&[], &allocs, s)),
        Err(InternCap::Keys)
    );
    assert_eq!(allocs.load(Ordering::Relaxed), 0);

    let zero_bytes = KeyPool::new(4, 0);
    assert_eq!(
        zero_bytes.try_intern_with("a", |s| alloc_static(&[], &allocs, s)),
        Err(InternCap::Bytes)
    );
    assert_eq!(allocs.load(Ordering::Relaxed), 0);

    let empty = zero_bytes
        .try_intern_with("", |s| alloc_static(EMPTY, &allocs, s))
        .expect("empty key consumes zero bytes");
    assert_eq!(empty.as_str(), "");
    assert_eq!(allocs.load(Ordering::Relaxed), 1);
}

#[test]
fn key_pool_enforces_byte_cap_without_allocating() {
    const NAMES: &[&str] = &["abcd", "efgh", ""];
    let pool = KeyPool::new(16, 8);
    let allocs = AtomicUsize::new(0);

    let k1 = pool
        .try_intern_with("abcd", |s| alloc_static(NAMES, &allocs, s))
        .expect("first 4 bytes");
    let k2 = pool
        .try_intern_with("efgh", |s| alloc_static(NAMES, &allocs, s))
        .expect("next 4 bytes hit exact cap");
    assert_eq!(k1.as_str(), "abcd");
    assert_eq!(k2.as_str(), "efgh");
    assert_eq!(allocs.load(Ordering::Relaxed), 2);

    assert_eq!(
        pool.try_intern_with("ij", |s| alloc_static(&[], &allocs, s)),
        Err(InternCap::Bytes)
    );
    assert_eq!(
        pool.try_intern_with("0123456789", |s| alloc_static(&[], &allocs, s)),
        Err(InternCap::Bytes)
    );
    assert_eq!(pool.lookup("0123456789"), None);
    assert_eq!(allocs.load(Ordering::Relaxed), 2);

    // Existing key and a 0-byte key still succeed while bytes == max_bytes and len < max_keys.
    assert_eq!(
        pool.try_intern_with("abcd", |s| alloc_static(&[], &allocs, s)),
        Ok(k1)
    );
    let empty = pool
        .try_intern_with("", |s| alloc_static(NAMES, &allocs, s))
        .expect("zero-byte key fits at exact byte cap");
    assert_eq!(empty.as_str(), "");
    assert_eq!(allocs.load(Ordering::Relaxed), 3);

    let read = pool.table.read().expect("read lock");
    assert_eq!(read.set.len(), 3);
    assert_eq!(read.bytes, 8);
}

#[test]
fn key_pool_byte_cap_handles_usize_max_without_overflow() {
    const NAMES: &[&str] = &["seed"];
    let pool = KeyPool::new(16, usize::MAX);
    let allocs = AtomicUsize::new(0);

    let seed = pool
        .try_intern_with("seed", |s| alloc_static(NAMES, &allocs, s))
        .expect("seed");
    assert_eq!(seed.as_str(), "seed");

    pool.table.write().expect("write lock").bytes = usize::MAX - 2;
    assert_eq!(
        pool.try_intern_with("overflow", |s| alloc_static(&[], &allocs, s)),
        Err(InternCap::Bytes)
    );
    assert_eq!(allocs.load(Ordering::Relaxed), 1);
}

#[test]
fn key_pool_intern_panics_on_entry_cap_without_poisoning_lock() {
    const NAMES: &[&str] = &["one", "two"];
    let pool = KeyPool::new(2, 64);
    let allocs = AtomicUsize::new(0);

    let k1 = pool.intern_with("one", |s| alloc_static(NAMES, &allocs, s));
    let k2 = pool.intern_with("two", |s| alloc_static(NAMES, &allocs, s));
    assert_eq!(allocs.load(Ordering::Relaxed), 2);

    let err = catch_unwind(AssertUnwindSafe(|| {
        pool.intern_with("three", |s| alloc_static(&[], &allocs, s))
    }))
    .expect_err("intern past entry cap must panic");
    let msg = panic_message(err);
    assert!(msg.contains("exceeded 2 keys"), "got {msg:?}");
    assert!(msg.contains("\"three\""), "got {msg:?}");

    assert!(!pool.table.is_poisoned());
    assert!(pool.table.read().is_ok());
    assert_eq!(allocs.load(Ordering::Relaxed), 2);
    assert_eq!(pool.lookup("one"), Some(k1));
    assert_eq!(
        pool.intern_with("two", |s| alloc_static(&[], &allocs, s)),
        k2
    );
}

#[test]
fn key_pool_intern_panics_on_byte_cap_with_truncated_multibyte_preview() {
    let pool = KeyPool::new(16, 16);
    let allocs = AtomicUsize::new(0);
    // 'x' at byte 0 pushes every 2-byte 'é' across odd boundaries so byte 128 splits a character.
    let huge = format!("x{}", "é".repeat(500));
    assert_eq!(huge.len(), 1001);

    let err = catch_unwind(AssertUnwindSafe(|| {
        pool.intern_with(&huge, |s| alloc_static(&[], &allocs, s))
    }))
    .expect_err("intern past byte cap must panic");
    let msg = panic_message(err);
    assert!(msg.contains("exceeded 16 bytes"), "got {msg:?}");
    assert!(msg.contains("... (1001 bytes)"), "got {msg:?}");
    assert!(msg.len() < huge.len(), "unbounded message: {msg:?}");
    assert!(!pool.table.is_poisoned());
    assert_eq!(allocs.load(Ordering::Relaxed), 0);
}

#[test]
fn key_pool_recovers_if_lock_is_already_poisoned() {
    const NAMES: &[&str] = &["kept", "fresh"];
    let pool = KeyPool::new(4, 64);
    let allocs = AtomicUsize::new(0);

    let kept = pool
        .try_intern_with("kept", |s| alloc_static(NAMES, &allocs, s))
        .expect("intern kept");

    let poison_err = catch_unwind(AssertUnwindSafe(|| {
        let _guard = pool.table.write().expect("write lock");
        panic!("intentional poison");
    }))
    .expect_err("intentional poison panic");
    assert_eq!(panic_message(poison_err), "intentional poison");
    assert!(pool.table.is_poisoned());

    assert_eq!(pool.lookup("kept"), Some(kept));
    let fresh = pool
        .try_intern_with("fresh", |s| alloc_static(NAMES, &allocs, s))
        .expect("intern after poison recovery");
    assert_eq!(fresh.as_str(), "fresh");
    assert_eq!(allocs.load(Ordering::Relaxed), 2);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn key_pool_concurrent_duplicate_intern_allocates_once() {
    const NAMES: &[&str] = &["shared"];
    const THREADS: usize = 4;
    let pool = KeyPool::new(1, 64);
    let allocs = AtomicUsize::new(0);
    let barrier = std::sync::Barrier::new(THREADS);

    let interned: Vec<Key> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..THREADS)
            .map(|_| {
                scope.spawn(|| {
                    let owned = String::from("shared");
                    barrier.wait();
                    pool.try_intern_with(&owned, |s| alloc_static(NAMES, &allocs, s))
                        .expect("concurrent duplicate intern succeeds at cap 1")
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("worker panicked"))
            .collect()
    });

    assert_eq!(allocs.load(Ordering::Relaxed), 1);
    let first_ptr = interned[0].as_str().as_ptr();
    for key in &interned {
        assert_eq!(key.as_str(), "shared");
        assert_eq!(key.as_str().as_ptr(), first_ptr);
    }
}

#[test]
fn format_key_preview_preserves_short_and_truncates_utf8_boundaries() {
    assert_eq!(format_key_preview("hello"), "\"hello\"");

    let exact = "a".repeat(MAX_PANIC_KEY_PREVIEW_BYTES);
    let exact_preview = format_key_preview(&exact);
    assert!(!exact_preview.contains("... ("), "got {exact_preview:?}");

    let over = "a".repeat(MAX_PANIC_KEY_PREVIEW_BYTES + 1);
    let over_preview = format_key_preview(&over);
    assert!(
        over_preview.ends_with(&format!("... ({} bytes)", MAX_PANIC_KEY_PREVIEW_BYTES + 1)),
        "got {over_preview:?}"
    );

    let emoji = format!("a{}", "🦀".repeat(40));
    let emoji_preview = format_key_preview(&emoji);
    assert!(emoji_preview.ends_with("... (161 bytes)"), "got {emoji_preview:?}");
}

#[test]
fn global_key_and_host_ctx_try_key_roundtrip() {
    assert_eq!(MAX_INTERNED_KEYS, 4096);
    assert_eq!(MAX_INTERNED_BYTES, 1024 * 1024);

    const STATIC_KEY: Key = Key::new("rune_bridge_test_const_only_key");
    assert_eq!(STATIC_KEY.as_str(), "rune_bridge_test_const_only_key");
    assert_eq!(Key::lookup("rune_bridge_test_const_only_key"), None);

    let dyn_name = String::from("rune_bridge_test_roundtrip_key");
    let interned = Key::try_intern(&dyn_name).expect("try_intern below cap");
    assert_eq!(interned.as_str(), dyn_name.as_str());
    assert_eq!(Key::lookup(&dyn_name), Some(interned));
    assert_eq!(Key::intern(&dyn_name), interned);
    assert_eq!(
        Key::intern(&dyn_name).as_str().as_ptr(),
        interned.as_str().as_ptr()
    );

    let oversized = "z".repeat(MAX_INTERNED_BYTES + 1);
    assert_eq!(Key::try_intern(&oversized), None);
    assert_eq!(Key::lookup(&oversized), None);

    let err = catch_unwind(|| Key::intern(&oversized))
        .expect_err("global Key::intern rejects oversized key");
    let msg = panic_message(err);
    assert!(msg.contains("exceeded"), "got {msg:?}");
    assert!(msg.contains("bytes"), "got {msg:?}");
    assert!(!keys().table.is_poisoned());
    assert_eq!(Key::lookup(&dyn_name), Some(interned));

    let mut session = Session::start(psychoscript::Limits::default())
        .map_err(crate::ScriptError::from)
        .expect("start session");
    session
        .with_ctx(|ctx| {
            let obj = ctx.new_object(1);
            let k = ctx.try_key(&dyn_name).expect("ctx.try_key");
            assert_eq!(k, interned);
            ctx.obj_set(obj, k, Val::num(99.0));
            assert_eq!(ctx.obj_get_f64(obj, k), Some(99.0));

            let ctx_ref: &HostCtx<'_> = ctx;
            assert_eq!(ctx_ref.try_key(&dyn_name), Some(interned));
            assert_eq!(ctx_ref.try_key(&oversized), None);
        })
        .map_err(crate::ScriptError::from)
        .expect("with_ctx");
}

#[test]
fn key_pool_retained_bytes_tracks_interned_strings_and_respects_caps() {
    const NAMES: &[&str] = &["alpha_key", "beta_key"];
    let pool = KeyPool::new(2, 64);
    let allocs = AtomicUsize::new(0);

    assert_eq!(pool.retained_bytes(), 0);
    let _k1 = pool
        .try_intern_with("alpha_key", |s| alloc_static(NAMES, &allocs, s))
        .expect("intern alpha_key");
    let after_first = pool.retained_bytes();
    assert!(after_first > "alpha_key".len());

    // Duplicate interning must not increase retained bytes.
    let _k1_dup = pool
        .try_intern_with("alpha_key", |s| alloc_static(&[], &allocs, s))
        .expect("duplicate alpha_key");
    assert_eq!(pool.retained_bytes(), after_first);

    let _k2 = pool
        .try_intern_with("beta_key", |s| alloc_static(NAMES, &allocs, s))
        .expect("intern beta_key");
    let after_second = pool.retained_bytes();
    assert!(after_second >= after_first + "beta_key".len());

    // Cap-rejected keys must not grow retained bytes.
    assert_eq!(
        pool.try_intern_with("gamma_key", |s| alloc_static(&[], &allocs, s)),
        Err(InternCap::Keys)
    );
    assert_eq!(pool.retained_bytes(), after_second);

    // Global key pool reports non-zero bounded bytes after interning.
    let _glob = Key::try_intern("rune_bridge_retained_bytes_probe").expect("intern probe");
    let global_bytes = key_pool_retained_bytes();
    assert!(global_bytes >= "rune_bridge_retained_bytes_probe".len());
    assert!(global_bytes <= MAX_INTERNED_BYTES + MAX_INTERNED_KEYS * 64);
}

#[test]
#[cfg(feature = "compiler")]
fn val_token_round_trips_inline_without_valbuf_slots_and_preserves_js_semantics() {
    assert_eq!(Val::MAX_TOKEN, (1u64 << 47) - 1);
    assert_eq!(Val::UI_TOKEN_BIT | Val::MAX_TOKEN, psychoscript::TOKEN_MASK);
    assert_eq!(Val::try_token(0).and_then(Val::as_token), Some(0));
    assert_eq!(
        Val::try_token(Val::MAX_TOKEN).and_then(Val::as_token),
        Some(Val::MAX_TOKEN)
    );
    assert!(Val::try_token(Val::UI_TOKEN_BIT).is_none());
    assert!(Val::try_token(Val::MAX_TOKEN + 1).is_none());
    assert_eq!(Val::token(Val::UI_TOKEN_BIT).as_token(), Some(0));
    assert_eq!(Val::token(u64::MAX).as_token(), Some(Val::MAX_TOKEN));
    assert!(Val::token(42).is_token());
    assert!(!Val::token(42).is_obj_ref());
    assert!(!Val::num(42.0).is_token());

    // Internal UI handle tokens stay strictly disjoint from public host tokens.
    let ui_tok = Val::ui_handle(42);
    assert!(!ui_tok.is_token());
    assert_eq!(ui_tok.as_token(), None);
    assert_eq!(ui_tok.as_ui_handle(), Some(42));
    assert_eq!(Val::token(42).as_ui_handle(), None);

    let mut session = Session::start(psychoscript::Limits::default())
        .map_err(crate::ScriptError::from)
        .expect("start session");
    session
        .with_ctx(|ctx| {
            assert_eq!(crate::Data::from_val(ctx, Val::token(1)), crate::Data::Nil);

            let make_tok = ctx.new_local_fn("makeTok", |_ctx, args| {
                let n = u64::from(args.get(0).as_u32().unwrap_or(0));
                Ok(Val::token((n << 20) | 7))
            });
            let read_tok = ctx.new_local_fn("readTok", |ctx, args| {
                let v = args.get(0);
                let mark = ctx.slot_mark();
                assert_eq!(ctx.type_name(v), "object");
                assert!(!ctx.is_object(v));
                assert!(!ctx.is_plain_object(v));
                assert!(!v.is_obj_ref());
                assert_eq!(ctx.slot_mark(), mark);
                Ok(match v.as_token() {
                    Some(payload) => Val::num(payload as f64),
                    None => Val::NULL,
                })
            });
            ctx.set_global("makeTok", make_tok);
            ctx.set_global("readTok", read_tok);

            let mark_before = ctx.slot_mark();
            let got = ctx
                .eval_module(
                    r#"
const a = makeTok(1);
const b = makeTok(2);
const max = makeTok(0x07ffffff);
if (typeof a !== "object") throw new Error("typeof");
if (!(a instanceof Object)) throw new Error("instanceof");
if (!Boolean(a)) throw new Error("truthy");
if (Object.keys(a).length !== 0) throw new Error("keys");
if (a !== a || a === b) throw new Error("eq");
if (readTok(a) !== (1 * 1048576 + 7)) throw new Error("read a");
if (readTok(b) !== (2 * 1048576 + 7)) throw new Error("read b");
return max;
"#,
                    "token_round_trip.js",
                )
                .unwrap_or_else(|e| panic!("eval failed: {}", ctx.format_val(e)));
            // Tokens never consume `ValBuf` slots when returned from JS.
            assert_eq!(ctx.slot_mark(), mark_before);
            assert_eq!(got.as_token(), Some((0x07ff_ffff_u64 << 20) | 7));
        })
        .map_err(crate::ScriptError::from)
        .expect("with_ctx");
}

#[test]
#[cfg(feature = "compiler")]
fn host_ctx_presized_objects_arrays_and_array_len_dense_and_sparse() {
    let mut session = Session::start(psychoscript::Limits::default())
        .map_err(crate::ScriptError::from)
        .expect("start session");
    session
        .with_ctx(|ctx| {
            let obj = ctx.new_object(8);
            for i in 0..8i32 {
                let k = format!("k{i}");
                ctx.obj_set_str(obj, &k, Val::from(i));
            }
            for i in 0..8i32 {
                let k = format!("k{i}");
                assert_eq!(ctx.obj_get_str(obj, &k).and_then(Val::as_i32), Some(i));
            }

            let empty = ctx.new_array(0);
            assert_eq!(ctx.array_len(empty), Some(0));

            let dense = ctx.new_array(48);
            for i in 0..48i32 {
                ctx.array_push(dense, Val::from(i));
            }
            assert_eq!(ctx.array_len(dense), Some(48));
            assert_eq!(ctx.array_get(dense, 0).and_then(Val::as_i32), Some(0));
            assert_eq!(ctx.array_get(dense, 47).and_then(Val::as_i32), Some(47));

            // Overflow `new_array_from` (> INLINE_VALS) uses `array_with_capacity` + `array_push`.
            let items: Vec<Val> = (0..40i32).map(Val::from).collect();
            let from_big = ctx.new_array_from(&items);
            assert_eq!(ctx.array_len(from_big), Some(40));
            assert_eq!(ctx.array_get(from_big, 39).and_then(Val::as_i32), Some(39));

            // Index >= MAX_ARRAY_LEN (10_000_000) sets SPARSE so `RawCtx::array_len` exercises
            // its JS `"length"` fallback past the O(1) dense fast path.
            let sparse = ctx
                .eval_module(
                    "const a = []; a[10000000] = 99; return a;",
                    "sparse_array_len.js",
                )
                .unwrap_or_else(|e| panic!("sparse eval failed: {}", ctx.format_val(e)));
            assert_eq!(ctx.array_len(sparse), Some(10_000_001));
            assert_eq!(
                ctx.array_get(sparse, 10_000_000).and_then(Val::as_i32),
                Some(99)
            );
        })
        .map_err(crate::ScriptError::from)
        .expect("with_ctx");
}
