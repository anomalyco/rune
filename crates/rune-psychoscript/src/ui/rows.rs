//! `ui.virtualList({ count, estimatedRowHeight, renderRow, rowKey?, version?, rowVersions?, onVisibleRows?, scrollToIndex?, key, ... })`:
//! vertical virtualized list over `El::virtual_rows_key_with` using JS 0-based indexing (`0..count`).

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use crate::bridge::{DirectArgs, HostCtx, Val};
use rune::{El, GrowthSpec, col};

use super::props::{self, Atom, Props, Value};
use super::view::{
    MAX_LIST_VERSION_ITEMS, MemoKeyBuf, mix, mix_salt, prefixed_id, prefixed_key, version_hash,
    version_hash_budget,
};
use super::{Callback, Event, StagedScrollKind, top, wrap_handle};
use crate::script::Inner;

const KEY_CACHE_CAP: usize = 65_536;
const ROW_KEY_BATCH: usize = 64;
const MAX_USIZE_BYTES: usize = 20;
const _: () = assert!(ROW_KEY_BATCH <= u8::MAX as usize);
const _: () = assert!(KEY_CACHE_CAP <= u32::MAX as usize);
const _: () = assert!(usize::BITS <= 64);
const SMALL_INDEX_KEYS_LEN: usize = 1024;
const SMALL_INDEX_BYTES_LEN: usize = 10 + 90 * 2 + 900 * 3 + 24 * 4;

const SMALL_INDEX_TABLE: ([u8; SMALL_INDEX_BYTES_LEN], [(u16, u8); SMALL_INDEX_KEYS_LEN]) = {
    let mut buf = [0u8; SMALL_INDEX_BYTES_LEN];
    let mut spans = [(0u16, 0u8); SMALL_INDEX_KEYS_LEN];
    let mut pos = 0usize;
    let mut i = 0usize;
    while i < SMALL_INDEX_KEYS_LEN {
        let start = pos;
        if i >= 1000 {
            buf[pos] = b'0' + (i / 1000) as u8;
            pos += 1;
        }
        if i >= 100 {
            buf[pos] = b'0' + ((i / 100) % 10) as u8;
            pos += 1;
        }
        if i >= 10 {
            buf[pos] = b'0' + ((i / 10) % 10) as u8;
            pos += 1;
        }
        buf[pos] = b'0' + (i % 10) as u8;
        pos += 1;
        spans[i] = (start as u16, (pos - start) as u8);
        i += 1;
    }
    assert!(pos == SMALL_INDEX_BYTES_LEN);
    (buf, spans)
};

static SMALL_INDEX_BYTES: [u8; SMALL_INDEX_BYTES_LEN] = SMALL_INDEX_TABLE.0;
static SMALL_INDEX_SPANS: [(u16, u8); SMALL_INDEX_KEYS_LEN] = SMALL_INDEX_TABLE.1;
static SMALL_INDEX_STR: &str = match std::str::from_utf8(&SMALL_INDEX_BYTES) {
    Ok(s) => s,
    Err(_) => panic!("ASCII decimal table is valid UTF-8"),
};

/// Formats `i` as decimal ASCII without allocating: `0..1024` borrow straight from the static
/// table and larger indices format into the caller's stack buffer.
#[inline]
fn format_index_key(buf: &mut [u8; MAX_USIZE_BYTES], mut i: usize) -> &str {
    if let Some(&(start, len)) = SMALL_INDEX_SPANS.get(i) {
        let start = usize::from(start);
        return &SMALL_INDEX_STR[start..start + usize::from(len)];
    }
    let mut pos = buf.len();
    loop {
        pos -= 1;
        buf[pos] = b'0' + (i % 10) as u8;
        i /= 10;
        if i == 0 {
            break;
        }
    }
    std::str::from_utf8(&buf[pos..]).unwrap_or_default()
}

#[derive(Clone)]
pub(crate) struct Spec {
    pub(crate) count: usize,
    pub(crate) estimate: f32,
    pub(crate) render: Rc<Callback>,
    pub(crate) key: Option<Rc<Callback>>,
    pub(crate) version: u64,
    pub(crate) row_versions: Option<Rc<[u64]>>,
    pub(crate) keys_version: Option<u64>,
    pub(crate) id: Rc<str>,
    pub(crate) visible: Option<Rc<Callback>>,
    pub(crate) gap: f32,
    pub(crate) inline: bool,
    pub(crate) dark: bool,
    pub(crate) reduced_motion: bool,
}

pub(crate) fn ui_virtual_list(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Val, Val> {
    let props_obj = args.get(0);
    if !ctx.is_object(props_obj) {
        return Err(ctx.error("ui.virtualList needs a props object"));
    }

    let built = (|| -> Result<u64, String> {
        let env = top(|f| f.env.clone()).ok_or("ui nodes can only be built while rendering")?;
        let mut p = Props::new(&env);
        let mut list = col();
        list.set_w_full();

        let (mut count, mut estimate, mut version, mut key) =
            (0usize, 32.0f32, None, None::<String>);
        let (mut render_val, mut row_key_val, mut visible_val, mut scroll_val) =
            (None, None, None, None);
        let (mut gap, mut own) = (0.0f32, true);
        let mut row_versions_val: Option<Val> = None;
        let mut scroll_to_index: Option<Option<i64>> = None;
        let mut err: Option<String> = None;

        ctx.obj_for_each_ui_prop(props_obj, |atom, name, val| {
            if err.is_some() {
                return;
            }
            match atom {
                Some(Atom::RowVersions) if ctx.is_array(val) => row_versions_val = Some(val),
                Some(Atom::RowVersions) if val.is_nullish() => {}
                Some(Atom::Version) => match version_hash(ctx, val) {
                    Ok(h) => version = Some(h),
                    Err(e) => err = Some(e),
                },
                Some(Atom::ScrollY) => match val.as_bool() {
                    Some(b) => own = b,
                    None => {
                        if let Err(e) = p.decode_val(&mut list, ctx, Atom::ScrollY, val, &env, false) {
                            err = Some(e);
                        }
                    }
                },
                Some(Atom::Key) => {
                    if let Some(s) = ctx.as_str(val) {
                        key = Some(s);
                    } else if let Some(n) = val.as_f64() {
                        key = Some(props::format_num(n));
                    } else if let Err(e) = p.decode_val(&mut list, ctx, Atom::Key, val, &env, false) {
                        err = Some(e);
                    }
                }
                Some(Atom::OnPress) => {
                    if let Err(e) = super::unknown_prop(&env, Some("virtualList"), "onPress") {
                        err = Some(e);
                    }
                }
                Some(
                    atom @ (Atom::Count
                    | Atom::EstimatedRowHeight
                    | Atom::RowVersions
                    | Atom::RenderRow
                    | Atom::RowKey
                    | Atom::OnVisibleRows
                    | Atom::OnScroll
                    | Atom::ScrollToIndex
                    | Atom::Gap),
                ) => props::with_value(ctx, val, |v| match (atom, v) {
                    (Atom::Count, Value::Num(n)) => {
                        if !(n.is_finite() && (0.0..=1_000_000.0).contains(&n)) {
                            err = Some("ui.virtualList count must be 0..1000000".into());
                        } else {
                            count = n as usize;
                        }
                    }
                    (Atom::EstimatedRowHeight, Value::Num(n)) => {
                        if !(n.is_finite() && (1.0..=100_000.0).contains(&n)) {
                            err =
                                Some("ui.virtualList estimatedRowHeight must be 1..100000".into());
                        } else {
                            estimate = n as f32;
                        }
                    }
                    (Atom::RenderRow, Value::Func) => render_val = Some(val),
                    (Atom::RowKey, Value::Func) => row_key_val = Some(val),
                    (Atom::RowKey, Value::Nil) => {}
                    (Atom::OnVisibleRows, Value::Func) => visible_val = Some(val),
                    (Atom::OnVisibleRows, Value::Nil) => {}
                    (Atom::OnScroll, Value::Func) => scroll_val = Some(val),
                    (Atom::OnScroll, Value::Nil) => {}
                    (Atom::OnScroll, other) => {
                        err = Some(format!(
                            "onScroll must be a function, got {}",
                            props::name(other)
                        ));
                    }
                    (Atom::ScrollToIndex, Value::Nil) => scroll_to_index = Some(None),
                    (Atom::ScrollToIndex, Value::Num(n)) if n.is_finite() => {
                        scroll_to_index = Some(Some(n.trunc() as i64));
                    }
                    (Atom::ScrollToIndex, _) => {
                        err = Some("ui.virtualList scrollToIndex must be a number".into());
                    }
                    (Atom::Gap, Value::Num(n)) => {
                        if !(n.is_finite() && (0.0..=100_000.0).contains(&n)) {
                            err = Some("ui.virtualList gap must be 0..100000".into());
                        } else {
                            gap = n as f32;
                        }
                    }
                    (atom, other) => {
                        err = Some(format!(
                            "ui.virtualList {atom:?} can't be a {}",
                            props::name(other)
                        ));
                    }
                }),
                Some(atom) if !atom.is_rich_only() => {
                    if let Err(e) = p.decode_val(&mut list, ctx, atom, val, &env, false) {
                        err = Some(e);
                    }
                }
                _ => {
                    if let Err(e) = super::unknown_prop(&env, Some("virtualList"), name) {
                        err = Some(e);
                    }
                }
            }
        });

        if let Some(e) = err {
            return Err(e);
        }

        let row_versions = match row_versions_val {
            Some(arr) => Some(read_versions(ctx, arr, count)?),
            None => None,
        };
        let render = render_val
            .and_then(|v| env.reference(ctx, v))
            .ok_or("ui.virtualList needs renderRow")?;
        let row_key = row_key_val.and_then(|v| env.reference(ctx, v));
        let visible = visible_val.and_then(|v| env.reference(ctx, v));
        if let Some(v) = scroll_val {
            p.on_scroll = env.reference(ctx, v);
        }

        let seq = env.list_seq.get();
        env.list_seq.set(seq.wrapping_add(1));
        let key = key.unwrap_or_else(|| format!("{}:list:{seq}", env.surface));

        // Scope `scrollToIndex` deduplication by active memo (`view.Memo` / `ui.each`) or surface
        // so sibling lists reusing a user key like `"list"` track independently.
        let track_key = top(|f| {
            let mut buf = if let Some(scope) = f.memo_scope.as_ref() {
                let mut b = MemoKeyBuf::new();
                b.push_str(scope.as_str());
                b
            } else {
                prefixed_key(&env.surface, "", env.event_tag)
            };
            buf.push_str("\0");
            buf.push_str(&key);
            buf
        })
        .ok_or("ui nodes can only be built while rendering")?;

        // Stage optional 0-based `scrollToIndex` natively; committed only if placed and built ok.
        let mut staged_scroll = None;
        if let Some(script) = env.script.upgrade() {
            match scroll_to_index {
                Some(Some(raw)) if raw >= 0 && count > 0 => {
                    let idx = usize::try_from(raw).unwrap_or(usize::MAX).min(count - 1);
                    if script.should_scroll_to(track_key.as_str(), idx) {
                        let resolved_row_key = match row_key_val {
                            Some(f) => {
                                match ctx.call_fn_val(f, Val::UNDEFINED, &[Val::from(idx)]) {
                                    Ok(v) => {
                                        if let Some(s) = ctx.as_str(v) {
                                            s
                                        } else if let Some(n) = v.as_f64() {
                                            props::format_num(n)
                                        } else {
                                            idx.to_string()
                                        }
                                    }
                                    Err(_) => idx.to_string(),
                                }
                            }
                            None => idx.to_string(),
                        };
                        staged_scroll = Some(StagedScrollKind::Queue {
                            id: script.alloc_scroll_to_id(),
                            track_key: track_key.into_string(),
                            list_key: key.clone(),
                            row_key: resolved_row_key,
                            idx,
                            inline: !own,
                        });
                    }
                }
                Some(_) | None => {
                    if script.has_scroll_to(track_key.as_str())
                        || top(|f| !f.staged_scrolls.is_empty()).unwrap_or(false)
                    {
                        staged_scroll = Some(StagedScrollKind::Clear {
                            track_key: track_key.into_string(),
                        });
                    }
                }
            }
        }

        let env_salt = mix_salt(env.salt, env.dark, env.reduced_motion, env.event_tag);
        let explicit_version = version;
        let version = mix(explicit_version.unwrap_or(env.version), env_salt);
        let keys_version = match (row_key.is_some(), explicit_version) {
            (false, _) => Some(mix(count as u64, env.salt)),
            (true, Some(v)) => Some(mix(mix(v, count as u64), env.salt)),
            (true, None) => Some(mix(mix(env.version, count as u64), env.salt)),
        };
        let spec = Spec {
            count,
            estimate,
            keys_version,
            version,
            row_versions: row_versions.map(|vs| vs.into_iter().map(|v| mix(v, version)).collect()),
            render,
            key: row_key,
            visible,
            gap,
            id: prefixed_id(&env.prefix, &key, env.event_tag).into(),
            inline: !own,
            dark: env.dark,
            reduced_motion: env.reduced_motion,
        };
        if own {
            p.scroll = Some((false, true));
        }
        p.key = Some(key);

        top(|frame| {
            let scroll = p.finish_unwrapped(&mut list, &frame.env, false, None, frame.attach);
            let mut el = (frame.attach.rows)(list, spec);
            if let Some(axes) = scroll {
                el = frame.env.wrap_scroll(el, axes);
            }
            frame.put_with_scroll_op(el, staged_scroll)
        })
        .ok_or("ui nodes can only be built while rendering")?
    })();

    let handle = built.map_err(|msg| ctx.error(&msg))?;
    Ok(wrap_handle(handle))
}

fn read_versions(ctx: &HostCtx<'_>, arr: Val, count: usize) -> Result<Vec<u64>, String> {
    const MAX_VERSIONS: usize = 1_000_000;
    let raw_len = ctx.array_len(arr).unwrap_or(0);
    if raw_len > MAX_VERSIONS {
        return Err(format!(
            "ui.virtualList rowVersions length must be 0..={MAX_VERSIONS}, got {raw_len}"
        ));
    }
    let len = raw_len.min(count);
    let mut out = Vec::with_capacity(len.min(1024));
    let mut total_budget = MAX_LIST_VERSION_ITEMS;
    for i in 0..len {
        let mark = ctx.slot_mark();
        let res = (|| {
            let item = ctx.try_array_get(arr, i).map_err(|e| ctx.format_val(e))?;
            version_hash_budget(ctx, item, &mut total_budget)
        })();
        ctx.truncate_slots(mark);
        let h = res.map_err(|e| row_version_err(i, &e))?;
        out.push(h);
    }
    Ok(out)
}

#[derive(Clone, Copy)]
struct KeySpan {
    start: u32,
    len: u32,
}

impl KeySpan {
    const FALLBACK: Self = Self {
        start: 0,
        len: u32::MAX,
    };
}

#[derive(Clone, Copy)]
struct BatchSlot {
    base: usize,
    offset: u32,
    len: u8,
}

impl BatchSlot {
    const EMPTY: Self = Self {
        base: 0,
        offset: 0,
        len: 0,
    };
}

enum CachedKey<'a> {
    Str(&'a str),
    Index,
}

/// Multi-batch chunked arena storing aligned [`ROW_KEY_BATCH`] windows (up to [`KEY_CACHE_CAP`]
/// total rows) in one flat UTF-8 buffer plus compact `(start, len)` spans, preserving
/// once-per-row-per-build `rowKey` calls without per-key `Rc<str>` allocations or an `FxHashMap`.
struct KeyCache {
    arena: String,
    spans: Vec<KeySpan>,
    batches: Vec<BatchSlot>,
    last_batch: Cell<BatchSlot>,
}

impl KeyCache {
    const fn new() -> Self {
        Self {
            arena: String::new(),
            spans: Vec::new(),
            batches: Vec::new(),
            last_batch: Cell::new(BatchSlot::EMPTY),
        }
    }

    #[inline]
    fn lookup_slot(&self, batch: BatchSlot, i: usize) -> Option<CachedKey<'_>> {
        let slot = i.checked_sub(batch.base)?;
        if slot >= usize::from(batch.len) {
            return None;
        }
        let span = *self.spans.get(batch.offset as usize + slot)?;
        if span.len == u32::MAX {
            return Some(CachedKey::Index);
        }
        let start = span.start as usize;
        Some(
            start
                .checked_add(span.len as usize)
                .and_then(|end| self.arena.get(start..end))
                .map_or(CachedKey::Index, CachedKey::Str),
        )
    }

    #[inline]
    fn get(&self, i: usize) -> Option<CachedKey<'_>> {
        if let Some(found) = self.lookup_slot(self.last_batch.get(), i) {
            return Some(found);
        }
        let base = (i / ROW_KEY_BATCH) * ROW_KEY_BATCH;
        let pos = self.batches.binary_search_by_key(&base, |b| b.base).ok()?;
        let batch = self.batches[pos];
        let found = self.lookup_slot(batch, i)?;
        self.last_batch.set(batch);
        Some(found)
    }

    fn insert(&mut self, base: usize, width: usize, batch: &[String]) {
        let width = width.min(ROW_KEY_BATCH);
        let remaining = KEY_CACHE_CAP.saturating_sub(self.spans.len());
        if width == 0 || width > remaining {
            return;
        }
        let stored = batch.len().min(width);
        let Some(added_bytes) = batch[..stored]
            .iter()
            .try_fold(0usize, |acc, key| acc.checked_add(key.len()))
        else {
            return;
        };
        let Some(new_arena_len) = self.arena.len().checked_add(added_bytes) else {
            return;
        };
        // Keep `len < u32::MAX` so no valid key collides with `KeySpan::FALLBACK`.
        if new_arena_len >= u32::MAX as usize {
            return;
        }
        let offset = self.spans.len() as u32;
        self.arena.reserve(added_bytes);
        self.spans.reserve(width);
        for key in &batch[..stored] {
            let start = self.arena.len() as u32;
            self.arena.push_str(key);
            self.spans.push(KeySpan {
                start,
                len: key.len() as u32,
            });
        }
        self.spans.resize(offset as usize + width, KeySpan::FALLBACK);
        let slot = BatchSlot {
            base,
            offset,
            len: width as u8,
        };
        match self.batches.binary_search_by_key(&base, |b| b.base) {
            Ok(pos) => self.batches[pos] = slot,
            Err(pos) => self.batches.insert(pos, slot),
        }
        self.last_batch.set(slot);
    }
}

/// Passes row `i`'s cached key as a short-lived `&str` to `use_key`, fetching and retaining the
/// aligned [`ROW_KEY_BATCH`] window on a miss (with the `RefCell` unborrowed while `compute_batch`
/// runs) and falling back to decimal `i` when out of range, detached, or missing from a short
/// batch.
fn with_row_key<R>(
    cache: &RefCell<KeyCache>,
    count: usize,
    i: usize,
    compute_batch: impl FnOnce(usize, usize) -> Option<Vec<String>>,
    use_key: impl FnOnce(&str) -> R,
) -> R {
    if i < count {
        let hit_index = {
            let cache_ref = cache.borrow();
            match cache_ref.get(i) {
                Some(CachedKey::Str(key)) => return use_key(key),
                Some(CachedKey::Index) => true,
                None => false,
            }
        };
        if !hit_index {
            let start = (i / ROW_KEY_BATCH) * ROW_KEY_BATCH;
            let end = start.saturating_add(ROW_KEY_BATCH).min(count);
            if let Some(fetched) = compute_batch(start, end) {
                cache.borrow_mut().insert(start, end - start, &fetched);
                if let Some(key) = fetched.get(i - start) {
                    return use_key(key.as_str());
                }
            }
        }
    }
    let mut buf = [0u8; MAX_USIZE_BYTES];
    use_key(format_index_key(&mut buf, i))
}

pub(crate) fn attach<S: 'static>(list: El, spec: Spec) -> El {
    let keys = spec.clone();
    let rows = spec.clone();
    let (keys_cache, rows_cache) = if spec.key.is_some() {
        let cache = Rc::new(RefCell::new(KeyCache::new()));
        (Some(Rc::clone(&cache)), Some(cache))
    } else {
        (None, None)
    };
    let (stack, viewport) = if spec.inline {
        (list, None)
    } else {
        (col().key("rows").w_full(), Some(list))
    };
    let mut stack = stack
        .gap(spec.gap)
        .growth(GrowthSpec::default())
        .virtual_rows_key_with(
            spec.count,
            spec.estimate,
            move |s: &S, i, emit| match (&keys.key, &keys_cache) {
                (Some(cb), Some(cache)) => with_row_key(
                    cache,
                    keys.count,
                    i,
                    |start, end| {
                        upgrade(&cb.script).and_then(|script| {
                            script.around_read(s, || script.row_keys_batch(cb, start, end))
                        })
                    },
                    emit,
                ),
                _ => {
                    let mut buf = [0u8; MAX_USIZE_BYTES];
                    emit(format_index_key(&mut buf, i));
                }
            },
            move |s: &S, i| {
                let Some(script) = upgrade(&rows.render.script) else {
                    return rune::el();
                };
                script
                    .around_read(s, || {
                        let memo_id = match (&rows.key, &rows_cache) {
                            (Some(cb), Some(cache)) => with_row_key(
                                cache,
                                rows.count,
                                i,
                                |start, end| Some(script.row_keys_batch(cb, start, end)),
                                |k| MemoKeyBuf::from_row_key(&rows.id, k),
                            ),
                            _ => {
                                let mut buf = [0u8; MAX_USIZE_BYTES];
                                MemoKeyBuf::from_row_key(&rows.id, format_index_key(&mut buf, i))
                            }
                        };
                        let version = rows
                            .row_versions
                            .as_ref()
                            .and_then(|vs| vs.get(i).copied())
                            .unwrap_or(rows.version);
                        let id = memo_id.as_str();
                        let row_key = &id[rows.id.len() + 1..];
                        rune::memo::memo_with_hash(id, version, || {
                            let (el, scroll_target) = script.row::<S>(&rows, i, id);
                            // `virtual_rows` replaces the row root's key with `row_key`.
                            if let Some(target_id) = scroll_target {
                                script.rekey_scroll_to(target_id, row_key);
                            }
                            el.key(id)
                        })
                    })
                    .unwrap_or_else(rune::el)
            },
        );
    if let Some(v) = spec.keys_version {
        stack = stack.virtual_rows_version(v);
    }
    if let Some(cb) = spec.visible {
        stack = stack.on_visible_rows(move |s: &mut S, range| {
            let Some(script) = cb.script.upgrade() else {
                return false;
            };
            // 0-based visible range [start, end)
            let event = Event {
                kind: "visible-rows",
                key: None,
                mods: None,
                rows: Some((range.start, range.end)),
                entered: None,
                scroll: None,
                drag: None,
                href: None,
                fields: Rc::new([]),
            };
            script.around_write(s, None, |tx| {
                let _ = script.handle(&cb, event, tx);
            });
            true
        });
    }
    match viewport {
        Some(viewport) => viewport.child(stack),
        None => stack,
    }
}

/// `ui.virtualList rowVersions[<i>]: <e>`, built off the per-row hash loop.
#[cold]
#[inline(never)]
fn row_version_err(i: usize, e: &str) -> String {
    format!("ui.virtualList rowVersions[{i}]: {e}")
}

fn upgrade(script: &Weak<Inner>) -> Option<Rc<Inner>> {
    script.upgrade()
}

#[cfg(test)]
#[cfg(feature = "compiler")]
#[path = "rows_tests.rs"]
mod tests;
