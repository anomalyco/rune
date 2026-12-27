//! `view.Memo(key, version, build)`, `view.Handler(fn)`, `view.dark`, `view.reducedMotion`,
//! and `ui.each(items, key, version, build)` (0-based).

use std::hash::{Hash, Hasher};

use crate::bridge::{DirectArgs, HostCtx, Val};
use rune::El;

use super::nodes::take_node_or_fragment;
use super::props::{self, Value};
use super::{rekey_memo_el, top, with_memo_scope, wrap_handle};

/// Maximum nesting depth for array memo version keys (also stops cyclic JS arrays).
const MAX_VERSION_DEPTH: usize = 8;
/// Maximum total units (elements + string chunks) visited across one memo version key.
const MAX_VERSION_ITEMS: usize = 4096;
/// Maximum total units visited across all items in one `ui.each` or `ui.virtualList` `rowVersions`.
pub(crate) const MAX_LIST_VERSION_ITEMS: usize = 1_048_576;
/// String bytes per extra budget unit (`1 + len / 256` total units per string).
const VERSION_STR_CHUNK_BYTES: usize = 256;

/// `view.Memo(key, version, build)`: caches the rendered subtree by `(key, version)`.
pub(crate) fn view_memo(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Val, Val> {
    let key_val = args.get(0);
    if !key_val.is_str() && key_val.as_f64().is_none() {
        let what = props::with_value(ctx, key_val, props::name);
        return Err(memo_key_err(ctx, what));
    }
    let version = version_hash(ctx, args.get(1)).map_err(|m| ctx.error(&m))?;
    let build_fn = args.get(2);
    if !ctx.is_fn(build_fn) {
        return Err(ctx.error("view.Memo needs a build function"));
    }
    // Format the key into an owned `MemoKeyBuf` before leaving `top` so the frame borrow ends
    // before `memo_with_hash` or any nested user JS runs, and without cloning `f.env.prefix`.
    let Some((salt, memo_key)) = top(|f| {
        (
            mix_salt(
                f.env.salt,
                f.env.dark,
                f.env.reduced_motion,
                f.env.event_tag,
            ),
            prefixed_val_key(ctx, key_val, &f.env.prefix, f.env.event_tag),
        )
    }) else {
        return Err(ctx.error("view.Memo can only be called while rendering"));
    };
    let memo_key = memo_key.map_err(|what| memo_key_err(ctx, what))?;
    let mut failed: Option<String> = None;
    let mut scroll_target = None;
    let el = rune::memo::memo_with_hash(memo_key.as_str(), mix(version, salt), || {
        let (el, target) = build_el(ctx, build_fn, &[], memo_key.as_str(), &mut failed, "view.Memo build");
        scroll_target = target;
        rekey_memo_el(el, target, memo_key.as_str())
    });
    if let Some(message) = failed {
        top(|f| f.env.memo_failed.set(true));
        drop(el);
        return Err(ctx.error(&message));
    }
    let handle = top(|f| f.put_with_scroll_target(el, scroll_target))
        .ok_or_else(|| ctx.error("view.Memo can only be called while rendering"))?
        .map_err(|m| ctx.error(&m))?;
    Ok(wrap_handle(handle))
}

/// `view.Handler(fn)`: identity helper for symmetry with hosts that wrap handlers.
pub(crate) fn view_handler(_ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Val, Val> {
    Ok(args.get(0))
}

/// `ui.each(items, key, version, build)`: per-item memoized list builder (0-based index).
pub(crate) fn ui_each(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Val, Val> {
    let items = args.get(0);
    let key_by = args.get(1);
    let ver_by = args.get(2);
    let build_fn = args.get(3);
    let valid_pick = |ctx: &HostCtx<'_>, v: Val| v.is_str() || ctx.is_fn(v);
    if !ctx.is_array(items)
        || !valid_pick(ctx, key_by)
        || !valid_pick(ctx, ver_by)
        || !ctx.is_fn(build_fn)
    {
        return Err(ctx.error(
            "ui.each needs items (array), a key and a version (field names or functions) and a build function",
        ));
    }
    const MAX_ITEMS: usize = 100_000;
    let len = ctx.array_len(items).unwrap_or(0);
    // Advance `each_seq` even for empty or rejected lists so sibling list prefixes stay stable,
    // and format `<prefix><surface>:each:<seq>:` before releasing the frame borrow.
    let Some((salt, event_tag, mut id_buf)) = top(|f| {
        let seq = f.env.each_seq.get();
        f.env.each_seq.set(seq.wrapping_add(1));
        let id_buf = if len > 0 && len <= MAX_ITEMS {
            format_each_prefix(&f.env.prefix, &f.env.surface, seq)
        } else {
            MemoKeyBuf::new()
        };
        (
            mix_salt(
                f.env.salt,
                f.env.dark,
                f.env.reduced_motion,
                f.env.event_tag,
            ),
            f.env.event_tag,
            id_buf,
        )
    }) else {
        return Err(ctx.error("ui.each can only be called while rendering"));
    };
    if len > MAX_ITEMS {
        return Err(each_too_many_err(ctx, len, MAX_ITEMS));
    }
    if len == 0 {
        return Ok(ctx.new_array(0));
    }
    let each_prefix_len = id_buf.len();
    let key_field = FieldName::from_val(ctx, key_by);
    let ver_field = FieldName::from_val(ctx, ver_by);
    let key_field = key_field.as_ref().map(FieldName::as_str);
    let ver_field = ver_field.as_ref().map(FieldName::as_str);
    let mut tag_buf = [0u8; MAX_EVENT_TAG_BYTES];
    let tag = format_event_tag(&mut tag_buf, event_tag);
    // `wrap_handle` produces a NaN-boxed `Val::Token` (zero JS heap objects or GC work), so
    // handles stay safely in `out` while user JS runs, then move into one pre-sized JS array.
    let mut out: Vec<Val> = Vec::with_capacity(len.min(1024));
    let mut total_budget = MAX_LIST_VERSION_ITEMS;

    for i in 0..len {
        let mark = ctx.slot_mark();
        let item = ctx.try_array_get(items, i)?;
        let key_val = eval_picker(ctx, item, i, key_by, key_field).map_err(|m| ctx.error(&m))?;
        id_buf.truncate(each_prefix_len);
        append_val_id(&mut id_buf, ctx, key_val, tag)
            .map_err(|what| each_key_err(ctx, i, what))?;
        let ver_val = eval_picker(ctx, item, i, ver_by, ver_field).map_err(|m| ctx.error(&m))?;
        let version = version_hash_budget(ctx, ver_val, &mut total_budget)
            .map_err(|e| each_item_err(ctx, i, &e))?;

        let mut failed: Option<String> = None;
        let mut scroll_target = None;
        let el = rune::memo::memo_with_hash(id_buf.as_str(), mix(version, salt), || {
            let (el, target) = build_el(ctx, build_fn, &[item, Val::from(i)], id_buf.as_str(), &mut failed, "ui.each build");
            scroll_target = target;
            rekey_memo_el(el, target, id_buf.as_str())
        });
        if let Some(message) = failed {
            top(|f| f.env.memo_failed.set(true));
            return Err(ctx.error(&message));
        }
        let handle = top(|f| f.put_with_scroll_target(el, scroll_target))
            .ok_or_else(|| ctx.error("ui.each can only be called while rendering"))?
            .map_err(|m| ctx.error(&m))?;
        out.push(wrap_handle(handle));
        ctx.truncate_slots(mark);
    }
    Ok(ctx.new_array_from(&out))
}

/// Formats a rejected `ui.each` or memo value out of line: only a bad view pays for it.
#[cold]
#[inline(never)]
fn view_err(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

#[cold]
#[inline(never)]
fn memo_key_err(ctx: &mut HostCtx<'_>, what: &str) -> Val {
    ctx.error(&format!("view.Memo key must be a string or number, got {what}"))
}

#[cold]
#[inline(never)]
fn each_too_many_err(ctx: &mut HostCtx<'_>, len: usize, max: usize) -> Val {
    ctx.error(&format!("ui.each: too many items ({len}; max {max})"))
}

#[cold]
#[inline(never)]
fn each_item_err(ctx: &mut HostCtx<'_>, i: usize, why: &str) -> Val {
    ctx.error(&format!("ui.each: item {i}: {why}"))
}

#[cold]
#[inline(never)]
fn each_key_err(ctx: &mut HostCtx<'_>, i: usize, what: &str) -> Val {
    ctx.error(&format!("ui.each: item {i}'s key must be a string or a number, got {what}"))
}

fn eval_picker(
    ctx: &mut HostCtx<'_>,
    item: Val,
    i: usize,
    picker: Val,
    field_name: Option<&str>,
) -> Result<Val, String> {
    if let Some(name) = field_name {
        if !ctx.is_object(item) {
            return Err(view_err(format_args!(
                "ui.each: item {i} is a {}, not an object with fields",
                ctx.type_name(item)
            )));
        }
        return Ok(ctx.obj_get_str(item, name).unwrap_or(Val::UNDEFINED));
    }
    ctx.call_fn_val(picker, Val::UNDEFINED, &[item, Val::from(i)])
        .map_err(|e| ctx.format_val(e))
}

fn build_el(
    ctx: &mut HostCtx<'_>,
    build_fn: Val,
    call_args: &[Val],
    scope: &str,
    failed: &mut Option<String>,
    what: &str,
) -> (El, Option<u64>) {
    let checkpoint = top(|f| f.staged_scrolls.len()).unwrap_or(0);
    let built = with_memo_scope(scope, || match ctx.call_fn_val(build_fn, Val::UNDEFINED, call_args) {
        Err(e) => {
            *failed = Some(ctx.format_val(e));
            (rune::el(), None)
        }
        Ok(out) => match take_node_or_fragment(ctx, out, what) {
            Ok(built) => built,
            Err(message) => {
                *failed = Some(message);
                (rune::el(), None)
            }
        },
    });
    if failed.is_some() {
        top(|f| {
            f.staged_scrolls.truncate(checkpoint);
            f.drop_taken_scrolls();
        });
    }
    built
}

/// Fixed-width 64-bit nonlinear mixer (identical on native and `wasm32`).
///
/// Uses the bijective SplitMix64 finalizer at every step so ordered tuples of IEEE-754 floats
/// (where small integers differ only in high bits) avalanche across all 64 bits.
struct VersionHasher {
    state: u64,
}

impl VersionHasher {
    #[inline]
    const fn new() -> Self {
        Self {
            state: 0x243F_6A88_85A3_08D3,
        }
    }

    #[inline]
    const fn mix64(mut x: u64) -> u64 {
        x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^ (x >> 31)
    }

    #[inline]
    fn write_u64(&mut self, word: u64) {
        let next = self
            .state
            .wrapping_add(0x9E37_79B9_7F4A_7C15)
            ^ Self::mix64(word.wrapping_add(0x517C_C1B7_2722_0A95));
        self.state = Self::mix64(next);
    }

    #[inline]
    fn write_tag(&mut self, tag: u8) {
        self.write_u64(u64::from(tag));
    }

    #[inline]
    fn write_bytes(&mut self, bytes: &[u8]) {
        self.write_u64(bytes.len() as u64);
        let (chunks, rem) = bytes.as_chunks::<8>();
        for &chunk in chunks {
            self.write_u64(u64::from_le_bytes(chunk));
        }
        if !rem.is_empty() {
            let mut buf = [0u8; 8];
            buf[..rem.len()].copy_from_slice(rem);
            self.write_u64(u64::from_le_bytes(buf));
        }
    }

    #[inline]
    const fn finish(self) -> u64 {
        Self::mix64(self.state)
    }
}

struct VersionBudget<'a> {
    item: usize,
    total: &'a mut usize,
}

impl VersionBudget<'_> {
    #[inline]
    fn spend(&mut self, cost: usize) -> Result<(), String> {
        if cost > self.item {
            return Err(view_err(format_args!(
                "a memo version exceeds max per-key budget ({MAX_VERSION_ITEMS})"
            )));
        }
        if cost > *self.total {
            return Err(view_err(format_args!(
                "memo versions exceed max aggregate budget ({MAX_LIST_VERSION_ITEMS})"
            )));
        }
        self.item -= cost;
        *self.total -= cost;
        Ok(())
    }
}

/// Canonical IEEE-754 bit pattern so `-0.0` hashes identically to `+0.0` (matching JS `===`)
/// and any `NaN` payload hashes consistently across frames.
#[inline]
fn canonical_f64_bits(n: f64) -> u64 {
    if n == 0.0 {
        0.0_f64.to_bits()
    } else if n.is_nan() {
        f64::NAN.to_bits()
    } else {
        n.to_bits()
    }
}

/// Hashes a memo version value: null/undefined, boolean, number, string, or nested JS arrays
/// thereof (up to [`MAX_VERSION_DEPTH`] nesting levels and [`MAX_VERSION_ITEMS`] total units).
///
/// Uses a fixed-width 64-bit SplitMix64 mixer with per-kind domain tags and length prefixes so
/// `[1, 23] != [12, 3]`, `[0, 2] != [2, 0]`, `"12" != 12`, `[1, "a"] != "1:a"`, and
/// `["ab", "c"] != ["a", "bc"]` on both native and `wasm32`.
pub(crate) fn version_hash(ctx: &HostCtx<'_>, v: Val) -> Result<u64, String> {
    let mut total = MAX_VERSION_ITEMS;
    version_hash_budget(ctx, v, &mut total)
}

/// Like [`version_hash`], charging visited elements and long strings (`1 + len / 256` units)
/// against a shared cross-item `total_budget` (while still enforcing [`MAX_VERSION_ITEMS`] per
/// key and [`MAX_VERSION_DEPTH`] nesting) and rolling back temporary `HostCtx` value slots.
pub(crate) fn version_hash_budget(
    ctx: &HostCtx<'_>,
    v: Val,
    total_budget: &mut usize,
) -> Result<u64, String> {
    let mut h = VersionHasher::new();
    let mut budgets = VersionBudget {
        item: MAX_VERSION_ITEMS,
        total: total_budget,
    };
    let mark = ctx.slot_mark();
    let res = (|| {
        if !ctx.is_array(v) {
            budgets.spend(1)?;
        }
        hash_version(ctx, v, 0, &mut budgets, &mut h)
    })();
    ctx.truncate_slots(mark);
    res?;
    Ok(h.finish())
}

fn hash_version(
    ctx: &HostCtx<'_>,
    v: Val,
    depth: usize,
    budgets: &mut VersionBudget<'_>,
    h: &mut VersionHasher,
) -> Result<(), String> {
    if ctx.is_array(v) {
        if depth >= MAX_VERSION_DEPTH {
            return Err(view_err(format_args!(
                "a memo version array exceeds max nesting depth ({MAX_VERSION_DEPTH})"
            )));
        }
        let len = ctx.array_len(v).unwrap_or(0);
        if len == 0 {
            if depth == 0 {
                budgets.spend(1)?;
            }
        } else {
            budgets.spend(len)?;
        }
        h.write_tag(4);
        h.write_u64(len as u64);
        for i in 0..len {
            let item = ctx.try_array_get(v, i).map_err(|e| ctx.format_val(e))?;
            hash_version(ctx, item, depth + 1, budgets, h)?;
        }
        h.write_tag(0xFE);
        return Ok(());
    }
    props::with_value(ctx, v, |val| match val {
        Value::Nil => {
            h.write_tag(0);
            Ok(())
        }
        Value::Bool(b) => {
            h.write_tag(1);
            h.write_u64(u64::from(b));
            Ok(())
        }
        Value::Num(n) => {
            h.write_tag(2);
            h.write_u64(canonical_f64_bits(n));
            Ok(())
        }
        Value::Str(s) => {
            // Base unit (1) was already reserved by the caller or parent array; charge extra
            // chunks for long strings (`1 + len / 256` total).
            let extra = s.len() / VERSION_STR_CHUNK_BYTES;
            if extra > 0 {
                budgets.spend(extra)?;
            }
            h.write_tag(3);
            h.write_bytes(s.as_bytes());
            Ok(())
        }
        other => Err(view_err(format_args!(
            "a memo version must be null, undefined, a boolean, a number, a string, or an array of them, got {}",
            props::name(other)
        ))),
    })
}

pub(crate) fn mix(version: u64, salt: u64) -> u64 {
    let mut h = rune_core::fx::FxHasher::default();
    (version, salt).hash(&mut h);
    h.finish()
}

pub(crate) fn mix_version(version: u64, salt: u64, generation: u64) -> u64 {
    let mut h = rune_core::fx::FxHasher::default();
    (version, salt, generation).hash(&mut h);
    h.finish()
}

pub(crate) fn mix_salt(salt: u64, dark: bool, reduced_motion: bool, event_tag: Option<u64>) -> u64 {
    let mut h = rune_core::fx::FxHasher::default();
    (salt, dark, reduced_motion, event_tag).hash(&mut h);
    h.finish()
}

/// Inline stack capacity for formatted memo keys before spilling to a heap `String`.
pub(super) const INLINE_KEY_BYTES: usize = 128;
/// Inline stack capacity for `ui.each` field-name pickers before spilling to a heap `String`.
const INLINE_FIELD_BYTES: usize = 64;
/// Maximum formatted byte length of a `u32` (`4294967295`).
const MAX_U32_BYTES: usize = 10;
/// Maximum formatted byte length of an optional event tag (`'@'` + up to 20 digits for `u64::MAX`).
const MAX_EVENT_TAG_BYTES: usize = 21;

/// Stack-backed UTF-8 copy of a `ui.each` field-name picker, freeing `HostCtx`'s shared string
/// borrow before `obj_get_str` mutably borrows the VM context.
enum FieldName {
    Inline {
        buf: [u8; INLINE_FIELD_BYTES],
        len: usize,
    },
    Heap(String),
}

impl FieldName {
    #[inline]
    fn from_val(ctx: &HostCtx<'_>, v: Val) -> Option<Self> {
        ctx.with_str(v, Self::from_str_slice)
    }

    #[inline]
    fn from_str_slice(s: &str) -> Self {
        if s.len() <= INLINE_FIELD_BYTES {
            let mut buf = [0u8; INLINE_FIELD_BYTES];
            buf[..s.len()].copy_from_slice(s.as_bytes());
            Self::Inline { buf, len: s.len() }
        } else {
            Self::Heap(s.to_owned())
        }
    }

    #[inline]
    fn as_str(&self) -> &str {
        match self {
            Self::Inline { buf, len } => {
                std::str::from_utf8(&buf[..*len]).expect("FieldName only stores valid UTF-8")
            }
            Self::Heap(owned) => owned.as_str(),
        }
    }
}

/// Stack-backed UTF-8 buffer for `<prefix><key>[@<tag>]` memo keys, spilling to `String` only
/// past [`INLINE_KEY_BYTES`]. Owned on the caller's stack (never in thread-local storage), so
/// nested memo builds can format keys concurrently without reentrancy conflicts.
pub(crate) enum MemoKeyBuf {
    Inline {
        buf: [u8; INLINE_KEY_BYTES],
        len: usize,
    },
    Heap(String),
}

impl MemoKeyBuf {
    #[inline]
    pub(crate) const fn new() -> Self {
        Self::Inline {
            buf: [0; INLINE_KEY_BYTES],
            len: 0,
        }
    }

    /// Builds `<prefix>/<suffix>` inline on the stack, spilling losslessly to a single-allocation
    /// `String` only when the combined byte length exceeds [`INLINE_KEY_BYTES`].
    #[inline]
    pub(super) fn from_row_key(prefix: &str, suffix: &str) -> Self {
        let p = prefix.len();
        let s = suffix.len();
        if let Some(total) = p.checked_add(1).and_then(|n| n.checked_add(s))
            && total <= INLINE_KEY_BYTES
        {
            let mut buf = [0u8; INLINE_KEY_BYTES];
            buf[..p].copy_from_slice(prefix.as_bytes());
            buf[p] = b'/';
            buf[p + 1..total].copy_from_slice(suffix.as_bytes());
            Self::Inline { buf, len: total }
        } else {
            Self::row_key_heap(prefix, suffix)
        }
    }

    #[cold]
    #[inline(never)]
    fn row_key_heap(prefix: &str, suffix: &str) -> Self {
        let mut owned =
            String::with_capacity(prefix.len().saturating_add(1).saturating_add(suffix.len()));
        owned.push_str(prefix);
        owned.push('/');
        owned.push_str(suffix);
        Self::Heap(owned)
    }

    #[inline]
    pub(crate) fn push_str(&mut self, s: &str) {
        let bytes = s.as_bytes();
        match self {
            Self::Inline { buf, len } if bytes.len() <= INLINE_KEY_BYTES - *len => {
                let end = *len + bytes.len();
                buf[*len..end].copy_from_slice(bytes);
                *len = end;
            }
            Self::Inline { .. } => self.spill_and_push(s),
            Self::Heap(owned) => owned.push_str(s),
        }
    }

    #[cold]
    #[inline(never)]
    fn spill_and_push(&mut self, extra: &str) {
        let Self::Inline { buf, len } = self else {
            return;
        };
        let existing =
            std::str::from_utf8(&buf[..*len]).expect("MemoKeyBuf only appends valid UTF-8");
        let mut owned = String::with_capacity(existing.len().saturating_add(extra.len()));
        owned.push_str(existing);
        owned.push_str(extra);
        *self = Self::Heap(owned);
    }

    #[inline]
    fn len(&self) -> usize {
        match self {
            Self::Inline { len, .. } => *len,
            Self::Heap(owned) => owned.len(),
        }
    }

    #[inline]
    fn truncate(&mut self, new_len: usize) {
        match self {
            Self::Inline { buf, len } => {
                if new_len < *len {
                    assert!(
                        buf[new_len] & 0xC0 != 0x80,
                        "MemoKeyBuf::truncate index is not a UTF-8 char boundary"
                    );
                    *len = new_len;
                }
            }
            Self::Heap(owned) => owned.truncate(new_len),
        }
    }

    #[inline]
    pub(crate) fn as_str(&self) -> &str {
        match self {
            Self::Inline { buf, len } => {
                std::str::from_utf8(&buf[..*len]).expect("MemoKeyBuf only appends valid UTF-8")
            }
            Self::Heap(owned) => owned.as_str(),
        }
    }

    #[inline]
    pub(crate) fn into_string(self) -> String {
        match self {
            Self::Inline { .. } => self.as_str().to_owned(),
            Self::Heap(owned) => owned,
        }
    }
}

impl std::fmt::Write for MemoKeyBuf {
    #[inline]
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.push_str(s);
        Ok(())
    }
}

/// Builds `<prefix><name>` (plus `@<tag>` when `event_tag` is active) in a single allocation
/// without `format!` overhead, so rendering the same surface or memo key under two different tags
/// in the same frame never collides in `rune::memo`.
pub(crate) fn prefixed_id(prefix: &str, name: &str, event_tag: Option<u64>) -> String {
    let extra = if event_tag.is_some() {
        MAX_EVENT_TAG_BYTES
    } else {
        0
    };
    let mut out = String::with_capacity(prefix.len() + name.len() + extra);
    out.push_str(prefix);
    out.push_str(name);
    append_event_tag(&mut out, event_tag);
    out
}

/// Builds `<prefix><name>` (plus `@<tag>` when `event_tag` is active) in a stack-backed
/// [`MemoKeyBuf`], allocating only when the formatted key exceeds [`INLINE_KEY_BYTES`].
pub(crate) fn prefixed_key(prefix: &str, name: &str, event_tag: Option<u64>) -> MemoKeyBuf {
    let mut tag_buf = [0u8; MAX_EVENT_TAG_BYTES];
    let tag = format_event_tag(&mut tag_buf, event_tag);
    if let Some(total) = prefix
        .len()
        .checked_add(name.len())
        .and_then(|n| n.checked_add(tag.len()))
        && total <= INLINE_KEY_BYTES
    {
        let mut buf = [0u8; INLINE_KEY_BYTES];
        let p = prefix.len();
        let n = name.len();
        buf[..p].copy_from_slice(prefix.as_bytes());
        buf[p..p + n].copy_from_slice(name.as_bytes());
        buf[p + n..total].copy_from_slice(tag.as_bytes());
        MemoKeyBuf::Inline { buf, len: total }
    } else {
        MemoKeyBuf::Heap(prefixed_id(prefix, name, event_tag))
    }
}

/// Builds `<prefix><key>` (plus optional `@<tag>`) directly from a borrowed JS string or number
/// into a stack-backed [`MemoKeyBuf`], spilling to the heap only past [`INLINE_KEY_BYTES`].
fn prefixed_val_key(
    ctx: &HostCtx<'_>,
    key_val: Val,
    prefix: &str,
    event_tag: Option<u64>,
) -> Result<MemoKeyBuf, &'static str> {
    props::with_value(ctx, key_val, |val| match val {
        Value::Str(s) => Ok(prefixed_key(prefix, s, event_tag)),
        Value::Num(n) => {
            let mut tag_buf = [0u8; MAX_EVENT_TAG_BYTES];
            let tag = format_event_tag(&mut tag_buf, event_tag);
            let mut out = if prefix.len().saturating_add(tag.len()) < INLINE_KEY_BYTES {
                let mut buf = MemoKeyBuf::new();
                buf.push_str(prefix);
                buf
            } else {
                let mut s = String::with_capacity(
                    prefix.len().saturating_add(24).saturating_add(tag.len()),
                );
                s.push_str(prefix);
                MemoKeyBuf::Heap(s)
            };
            super::values::write_num(&mut out, n);
            out.push_str(tag);
            Ok(out)
        }
        other => Err(props::name(other)),
    })
}

/// Builds `<prefix><surface>:each:<seq>:` in a [`MemoKeyBuf`], pre-sizing a heap `String` once
/// when the prefix itself exceeds [`INLINE_KEY_BYTES`].
fn format_each_prefix(prefix: &str, surface: &str, seq: u32) -> MemoKeyBuf {
    let mut seq_buf = [0u8; MAX_U32_BYTES];
    let seq_str = format_u32(&mut seq_buf, seq);
    let total = prefix
        .len()
        .saturating_add(surface.len())
        .saturating_add(7)
        .saturating_add(seq_str.len());
    let mut out = if total <= INLINE_KEY_BYTES {
        MemoKeyBuf::new()
    } else {
        MemoKeyBuf::Heap(String::with_capacity(total.saturating_add(32)))
    };
    out.push_str(prefix);
    out.push_str(surface);
    out.push_str(":each:");
    out.push_str(seq_str);
    out.push_str(":");
    out
}

/// Appends `<key><tag>` from a borrowed JS string or number to a [`MemoKeyBuf`] whose prefix has
/// already been written.
fn append_val_id(
    out: &mut MemoKeyBuf,
    ctx: &HostCtx<'_>,
    key_val: Val,
    tag: &str,
) -> Result<(), &'static str> {
    props::with_value(ctx, key_val, |val| match val {
        Value::Str(s) => {
            out.push_str(s);
            out.push_str(tag);
            Ok(())
        }
        Value::Num(n) => {
            super::values::write_num(out, n);
            out.push_str(tag);
            Ok(())
        }
        other => Err(props::name(other)),
    })
}

#[inline]
fn format_u32(buf: &mut [u8; MAX_U32_BYTES], mut n: u32) -> &str {
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    std::str::from_utf8(&buf[i..]).expect("ASCII digits")
}

#[inline]
fn format_event_tag(buf: &mut [u8; MAX_EVENT_TAG_BYTES], event_tag: Option<u64>) -> &str {
    let Some(mut tag) = event_tag else {
        return "";
    };
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (tag % 10) as u8;
        tag /= 10;
        if tag == 0 {
            break;
        }
    }
    i -= 1;
    buf[i] = b'@';
    std::str::from_utf8(&buf[i..]).expect("ASCII event tag")
}

#[inline]
fn append_event_tag(out: &mut String, event_tag: Option<u64>) {
    if event_tag.is_some() {
        let mut buf = [0u8; MAX_EVENT_TAG_BYTES];
        out.push_str(format_event_tag(&mut buf, event_tag));
    }
}

#[cfg(test)]
#[cfg(feature = "compiler")]
#[path = "view_tests.rs"]
mod tests;
