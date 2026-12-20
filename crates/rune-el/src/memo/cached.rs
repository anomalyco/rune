//! Cache lookup, hit recording, two-phase selector dep validation, build completion, and
//! pure-data subtree caching by 128-bit digest ([`PairHasher`], [`digest`], [`cached`]).

use std::fmt::Write;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use crate::El;

use super::key::{DigestKey, EntryKey, MemoKeySlot};
use super::reads::{
    DepScratch, Read, Reads, Replayed, Seen, dedup_deps, dedup_states, note_reads, recycle_reads,
    take_pooled_reads,
};
use super::{
    Built, BuiltRc, Entry, EntryCold, MemoCache, SCOPES, Scope, hash_of, keep_nested_rows,
    provided, retention,
};

const SCOPE_TAG_RETAINED: u64 = 0x7265_7461_696e_6564;
pub(super) const SCOPE_TAG_NAMED: u64 = 0x6e61_6d65_645f_6d65;
pub(super) const SCOPE_TAG_DIGEST: u64 = 0x6469_6765_7374_5f6d;

mod vrow;

#[cfg(any(test, feature = "test-helpers"))]
use vrow::LAZY_VROW_HASHES;
pub(super) use vrow::current_virtual_row;
#[doc(hidden)] pub use vrow::{in_virtual_row_lazy, in_virtual_row_lazy_bytes, virtual_list_seed};
pub use vrow::{
    VirtualRowResetGuard, VirtualRowScope, in_virtual_row_eager, restore_active_virtual_row,
};

/// Active enclosing memo/cached frame on `Scope::path`.
#[cfg_attr(debug_assertions, derive(Clone))]
#[doc(hidden)] pub enum ScopeFrame {
    Named {
        id: Rc<str>,
        scope_hash: u64,
        virtual_row: u64,
        retained_region: u64,
    },
    Digest {
        key: DigestKey,
        scope_hash: u64,
        retained_region: u64,
        /// Nearest enclosing named memo/region full path (for `evict_prefix`).
        owner_path: Option<Rc<str>>,
        /// Lazily formatted full `\0`-prefixed path ending with `/`, built only if a named
        /// `memo`/`region` runs inside this `cached()` closure.
        prefix: Option<Rc<str>>,
    },
}

/// Strips internal `\0`-prefixed `cached()` path segments so `ElementInfo::memo` only shows
/// public `memo` / `region` paths.
fn public_memo_id(id: &Rc<str>) -> Rc<str> {
    if !id.contains('\0') {
        return id.clone();
    }
    let mut out = String::with_capacity(id.len());
    for (i, seg) in id.split('/').filter(|seg| !seg.starts_with('\0')).enumerate() {
        if i > 0 {
            out.push('/');
        }
        out.push_str(seg);
    }
    out.into()
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn record_hit_on_entry(
    e: &mut Entry,
    gauges: &mut retention::MemoGauges,
    retained_index: &mut rune_core::HashMap<u64, rune_core::HashSet<EntryKey>>,
    retention: &mut retention::RetentionTrack,
    replayed: &mut Replayed,
    reads: &mut [Reads],
    nested_stack: &mut [Vec<EntryKey>],
    nested_scratch: &mut Vec<(EntryKey, u64)>,
    pass: u64,
    keep_epoch: u32,
    virtual_row: u64,
    retained_region: u64,
) -> (BuiltRc, Option<Rc<str>>) {
    if e.commit != keep_epoch {
        e.promoted = true;
        e.commit = keep_epoch;
    }
    retention::touch_and_revive(gauges, retention, e, pass);
    e.virtual_row = virtual_row;
    let prev_region = e.cold.retained_region;
    if prev_region != retained_region {
        if prev_region != 0 {
            retention::remove_retained_key(retained_index, prev_region, &e.id);
        }
        if retained_region != 0 {
            retained_index.entry(retained_region).or_default().insert(e.id.clone());
        }
        e.set_retained_region(retained_region);
        retention.invalidate();
    }
    if let Some(r) = e.reads.get() {
        r.replay_cx(replayed);
        note_reads(reads, &r.cx, &r.states, &r.deps, &r.deferred);
    }
    if e.built.has_retained {
        replayed.retained_seen = true;
    }
    if let Some(parent) = nested_stack.last_mut() {
        parent.push(e.id.clone());
    }
    if let Some(c) = e.cold.get()
        && !c.nested.is_empty()
    {
        nested_scratch.extend(c.nested.iter().map(|id| (id.clone(), virtual_row)));
    }
    (e.built.clone(), e.key.clone())
}

fn finish_hit(cache: &mut MemoCache, pass: u64) {
    cache.hits = cache.hits.wrapping_add(1);
    if !cache.nested_scratch.is_empty() {
        let keep_epoch = cache.keep_epoch as u32;
        let mut scratch = std::mem::take(&mut cache.nested_scratch);
        keep_nested_rows(cache, &mut scratch, pass, keep_epoch, true);
        cache.nested_scratch = scratch;
    }
}

fn finish_entry_reuse(
    s: &mut Scope,
    id: &EntryKey,
    built_id: u64,
    version: u64,
    pass: u64,
) -> Option<(BuiltRc, Option<Rc<str>>)> {
    let e = match id {
        EntryKey::Named(name) => s.cache.entries.get_mut(name)?,
        EntryKey::Digest(dk) => s.cache.digest_entries.get_mut(dk)?,
    };
    if e.pass == pass
        || e.built.id != built_id
        || e.version != version
        || !provided::ids_eq(&e.cold.provided, &s.provided)
        || e.reads.get().is_some_and(|r| !r.holds_sync(Some(&s.seen)))
    {
        return None;
    }
    let out = record_hit_on_entry(
        e,
        &mut s.cache.gauges,
        &mut s.cache.retained_index,
        &mut s.cache.retention,
        &mut s.replayed,
        &mut s.reads,
        &mut s.nested,
        &mut s.cache.nested_scratch,
        pass,
        s.cache.keep_epoch as u32,
        current_virtual_row(),
        s.retained_region,
    );
    finish_hit(&mut s.cache, pass);
    Some(out)
}

#[doc(hidden)] pub enum StepKey<'a> {
    Named { key: &'a mut dyn MemoKeySlot, raw_version: u64 },
    Digest { h1: u64, h2: u64 },
}

#[doc(hidden)] pub enum PrepStep {
    Reuse(BuiltRc, Option<Rc<str>>),
    Build {
        id: EntryKey,
        root_key: Option<Rc<str>>,
        version: u64,
        store: bool,
    },
    Plain,
}

/// Returns a stable hash identifying the active memo/region/cached/retained/virtual-row scope
/// during a view build, or `None` at root scope / outside a view build.
#[doc(hidden)]
pub fn current_memo_site_id() -> Option<u64> {
    SCOPES.with_borrow(|scopes| {
        let s = scopes.last()?;
        let scope = current_scope_hash(&s.path, s.retained_region);
        match (scope, current_virtual_row()) {
            (0, 0) => None,
            (h, 0) => Some(h),
            (0, vr) => Some(vr),
            (h, vr) => Some(hash_of(&(h, vr))),
        }
    })
}

#[inline]
pub(super) fn current_scope_hash(path: &[ScopeFrame], retained_region: u64) -> u64 {
    if let Some(frame) = path.last() {
        let (base, frame_retained) = match frame {
            ScopeFrame::Named { scope_hash, retained_region, .. }
            | ScopeFrame::Digest { scope_hash, retained_region, .. } => (*scope_hash, *retained_region),
        };
        if retained_region != 0 && retained_region != frame_retained {
            return hash_of(&(base, SCOPE_TAG_RETAINED, retained_region)).max(1);
        }
        base
    } else if retained_region != 0 {
        hash_of(&(SCOPE_TAG_RETAINED, retained_region)).max(1)
    } else {
        0
    }
}

#[inline]
pub(super) fn current_owner_path(path: &[ScopeFrame]) -> Option<Rc<str>> {
    match path.last()? {
        ScopeFrame::Named { id, .. } => Some(id.clone()),
        ScopeFrame::Digest { owner_path, .. } => owner_path.clone(),
    }
}

fn push_build_frame(s: &mut Scope, key: &EntryKey) {
    if let Some(parent) = s.nested.last_mut() {
        parent.push(key.clone());
    }
    let frame = match key {
        EntryKey::Named(id) => ScopeFrame::Named {
            scope_hash: hash_of(&(SCOPE_TAG_NAMED, id.as_ref())).max(1),
            id: id.clone(),
            virtual_row: current_virtual_row(),
            retained_region: s.retained_region,
        },
        EntryKey::Digest(dk) => ScopeFrame::Digest {
            key: *dk,
            scope_hash: hash_of(&(SCOPE_TAG_DIGEST, *dk)).max(1),
            retained_region: s.retained_region,
            owner_path: current_owner_path(&s.path),
            prefix: None,
        },
    };
    s.path.push(frame);
    s.nested.push(Vec::new());
    s.reads.push(take_pooled_reads());
}

#[inline]
fn frame_scope(f: &ScopeFrame) -> (u64, u64) {
    match f {
        ScopeFrame::Named { retained_region, virtual_row, .. } => (*retained_region, *virtual_row),
        ScopeFrame::Digest { retained_region, key, .. } => (*retained_region, key.virtual_row),
    }
}

#[inline]
fn push_scope_delta(buf: &mut String, retained: u64, vrow: u64, base_retained: u64, base_vrow: u64) -> bool {
    let mut wrote = false;
    if retained != 0 && retained != base_retained {
        write!(buf, "\0r{retained}/").ok();
        wrote = true;
    }
    if vrow != 0 && vrow != base_vrow {
        write!(buf, "\0v{vrow}/").ok();
        wrote = true;
    }
    wrote
}

/// Lazily formats a `\0`-prefixed scope path ending with `/` for `path[path.len() - 1]` (which
/// must be `ScopeFrame::Digest`), leaving that exact prefix in `buf`. Only called when a named
/// `memo`/`region` builds inside a `cached()` closure.
#[cold]
#[inline(never)]
fn ensure_digest_prefix(path: &mut [ScopeFrame], buf: &mut String) -> Rc<str> {
    let idx = path.len() - 1;
    if let ScopeFrame::Digest { prefix: Some(p), .. } = &path[idx] {
        return p.clone();
    }
    let parent = if idx > 0 {
        let scope = frame_scope(&path[idx - 1]);
        let (p, sep) = match &path[idx - 1] {
            ScopeFrame::Named { id, .. } => (id.clone(), true),
            ScopeFrame::Digest { prefix: Some(p), .. } => (p.clone(), false),
            ScopeFrame::Digest { prefix: None, .. } => (ensure_digest_prefix(&mut path[..idx], buf), false),
        };
        Some((p, sep, scope))
    } else {
        None
    };
    let ScopeFrame::Digest { key, retained_region, prefix, .. } = &mut path[idx] else {
        unreachable!("ensure_digest_prefix called on non-digest frame");
    };
    buf.clear();
    if let Some((p, needs_sep, (pr, pv))) = &parent {
        buf.push_str(p);
        if *needs_sep { buf.push('/'); }
        push_scope_delta(buf, *retained_region, key.virtual_row, *pr, *pv);
    } else if *retained_region != 0 {
        write!(buf, "\0r{retained_region}/").ok();
    }
    write!(buf, "\0{}:{:016x}:{:016x}:{}/", key.virtual_row, key.h1, key.h2, key.occ).ok();
    let built: Rc<str> = buf.as_str().into();
    *prefix = Some(built.clone());
    built
}

/// Writes the active nesting prefix (`<parent>/`, `\0r<region>/`, and/or `\0v<row>/`) into
/// `scratch`; returns `true` when a prefix was written. `public_memo_id` strips `\0`-prefixed
/// segments.
pub(super) fn write_scope_prefix(
    scratch: &mut String,
    path: &mut [ScopeFrame],
    retained_region: u64,
    virtual_row: u64,
    extra: usize,
) -> bool {
    scratch.clear();
    let Some(last) = path.last() else {
        let prefixed = push_scope_delta(scratch, retained_region, virtual_row, 0, 0);
        if prefixed { scratch.reserve(extra); }
        return prefixed;
    };
    let (frame_r, frame_v) = frame_scope(last);
    let needs_digest_prefix = match last {
        ScopeFrame::Named { id, .. } => {
            scratch.reserve(id.len() + 1 + extra);
            scratch.push_str(id);
            scratch.push('/');
            false
        }
        ScopeFrame::Digest { prefix: Some(p), .. } => {
            scratch.reserve(p.len() + extra);
            scratch.push_str(p);
            false
        }
        ScopeFrame::Digest { prefix: None, .. } => true,
    };
    if needs_digest_prefix { ensure_digest_prefix(path, scratch); }
    if push_scope_delta(scratch, retained_region, virtual_row, frame_r, frame_v) || needs_digest_prefix {
        scratch.reserve(extra);
    }
    true
}

#[inline(never)]
#[doc(hidden)] pub fn prepare_step(mut step_key: StepKey<'_>) -> PrepStep {
    let version_for = |step_key: &StepKey<'_>, env: u64| match step_key {
        StepKey::Named { raw_version, .. } => hash_of(&(*raw_version, env)),
        StepKey::Digest { h1, h2 } => hash_of(&(*h1, *h2, env)),
    };
    let is_named = matches!(step_key, StepKey::Named { .. });
    let mut deps = DepScratch::Empty;
    let first = SCOPES.with_borrow_mut(|scopes| {
        let Some(s) = scopes.last_mut().filter(|s| !s.verifying) else {
            return Ok(PrepStep::Plain);
        };
        let version = version_for(&step_key, s.env);
        let pass = s.cache.pass;
        let virtual_row = current_virtual_row();
        let mut store = true;
        let mut validate: Option<(EntryKey, u64)> = None;
        let mut reused: Option<(BuiltRc, Option<Rc<str>>)> = None;
        let (prefixed, digest_key, miss_label, hit_entry) = match &mut step_key {
            StepKey::Named { key, .. } => {
                let name = key.as_str();
                let prefixed = write_scope_prefix(
                    &mut s.cache.id_scratch,
                    &mut s.path,
                    s.retained_region,
                    virtual_row,
                    name.len(),
                );
                let hit = if prefixed {
                    s.cache.id_scratch.push_str(name);
                    s.cache.entries.get_mut(s.cache.id_scratch.as_str())
                } else {
                    s.cache.entries.get_mut(name)
                };
                (prefixed, None, Some(name), hit)
            }
            StepKey::Digest { h1, h2 } => {
                let (h1, h2) = (*h1, *h2);
                let scope = current_scope_hash(&s.path, s.retained_region);
                let occ = *s
                    .cache
                    .pure_counts
                    .entry((scope, virtual_row, h1, h2))
                    .and_modify(|c| *c += 1)
                    .or_insert(0);
                let dk = DigestKey { scope, virtual_row, h1, h2, occ };
                let hit = s.cache.digest_entries.get_mut(&dk);
                (false, Some(dk), None, hit)
            }
        };
        if let Some(e) = hit_entry {
            if e.pass == pass {
                if miss_label.is_some() {
                    store = false;
                }
            } else {
                let same_version = e.version == version;
                let same_provided = provided::ids_eq(&e.cold.provided, &s.provided);
                if let Some(label) = miss_label {
                    report_miss(label, same_version, same_provided, &e.reads, &s.seen);
                }
                if same_version
                    && same_provided
                    && e.reads.get().is_none_or(|r| r.holds_sync(Some(&s.seen)))
                {
                    let deps_check = e
                        .reads
                        .get()
                        .map_or(crate::tracked::DepsCheck::Hold, Reads::check_deps_inline);
                    match deps_check {
                        crate::tracked::DepsCheck::Hold => {
                            // Single-lookup, zero-allocation fast path (also handles clean `Selector<T>` deps).
                            reused = Some(record_hit_on_entry(
                                e,
                                &mut s.cache.gauges,
                                &mut s.cache.retained_index,
                                &mut s.cache.retention,
                                &mut s.replayed,
                                &mut s.reads,
                                &mut s.nested,
                                &mut s.cache.nested_scratch,
                                pass,
                                s.cache.keep_epoch as u32,
                                virtual_row,
                                s.retained_region,
                            ));
                        }
                        crate::tracked::DepsCheck::Missed(dep_id, rev) => {
                            if let Some(label) = miss_label {
                                report_miss_selector(label, dep_id, rev);
                            }
                        }
                        crate::tracked::DepsCheck::NeedsPull => {
                            if let Some(r) = e.reads.get() {
                                r.collect_deps(&mut deps);
                            }
                            let key = digest_key.map_or_else(|| e.id.clone(), EntryKey::Digest);
                            validate = Some((key, e.built.id));
                        }
                    }
                }
            }
        }
        if let Some((built, cached_key)) = reused {
            finish_hit(&mut s.cache, pass);
            return Ok(PrepStep::Reuse(built, cached_key));
        }
        if let Some((id, built_id)) = validate {
            #[cfg(any(test, feature = "test-helpers"))]
            {
                s.cache.dep_pull_validations += 1;
            }
            return Err((id, built_id, prefixed));
        }
        let (id, root_key) = match &mut step_key {
            StepKey::Named { key, .. } => {
                if prefixed {
                    let id: Rc<str> = s.cache.id_scratch.as_str().into();
                    (EntryKey::Named(id), None)
                } else {
                    let rc = key.take_rc();
                    (EntryKey::Named(rc.clone()), Some(rc))
                }
            }
            StepKey::Digest { .. } => (
                EntryKey::Digest(digest_key.expect("digest key computed")),
                None,
            ),
        };
        push_build_frame(s, &id);
        Ok(PrepStep::Build { id, root_key, version, store })
    });
    match first {
        Ok(step) => step,
        Err((id, built_id, prefixed)) => {
            // Pull-validate `Selector` dependencies outside the `SCOPES` borrow so selector
            // computations can never collide with TLS memo state.
            let missed_dep = deps.find_missed();
            drop(deps);
            if let (StepKey::Named { key, .. }, Some((dep_id, rev))) = (&step_key, missed_dep) {
                report_miss_selector(key.as_str(), dep_id, rev);
            }
            SCOPES.with_borrow_mut(|scopes| {
                let Some(s) = scopes.last_mut().filter(|s| !s.verifying) else {
                    return PrepStep::Plain;
                };
                let version = version_for(&step_key, s.env);
                let pass = s.cache.pass;
                if missed_dep.is_none()
                    && let Some((built, cached_key)) =
                        finish_entry_reuse(s, &id, built_id, version, pass)
                {
                    return PrepStep::Reuse(built, cached_key);
                }
                let store = !is_named
                    || match &id {
                        EntryKey::Named(name) => {
                            s.cache.entries.get(name).is_none_or(|e| e.pass != pass)
                        }
                        EntryKey::Digest(_) => true,
                    };
                let root_key = match &id {
                    EntryKey::Named(name) if !prefixed => Some(name.clone()),
                    _ => None,
                };
                push_build_frame(s, &id);
                PrepStep::Build { id, root_key, version, store }
            })
        }
    }
}

#[doc(hidden)] pub fn finish_build(
    el: El,
    id: EntryKey,
    version: u64,
    store: bool,
    region: bool,
    named: bool,
    tracked_scope: Option<crate::tracked::ReadScope>,
) -> El {
    SCOPES.with_borrow_mut(|scopes| {
        let Some(s) = scopes.last_mut() else {
            return el;
        };
        let frame = s.path.pop();
        let depth = s.path.len().min(u16::MAX as usize) as u16;
        let owner_path = match frame {
            Some(ScopeFrame::Digest { owner_path, .. }) => owner_path,
            _ => None,
        };
        let nested = s.nested.pop().unwrap_or_default();
        let mut reads = s.reads.pop().unwrap_or_default();
        if let Some(ts) = tracked_scope {
            ts.finish_generational_into(&mut reads.states, &mut reads.deps);
        }
        dedup_states(&mut reads.states);
        dedup_deps(&mut reads.deps);
        if !reads.is_empty() {
            note_reads(
                &mut s.reads,
                &reads.cx,
                &reads.states,
                &reads.deps,
                &reads.deferred,
            );
        }
        s.cache.misses = s.cache.misses.wrapping_add(1);
        #[cfg(any(test, feature = "test-helpers"))]
        {
            s.cache.builds += 1;
        }
        if !store {
            recycle_reads(reads);
            return el;
        }
        let entry_reads = if reads.is_empty() {
            recycle_reads(reads);
            crate::cold::Cold::NONE
        } else {
            crate::cold::Cold::from_owned(reads)
        };
        let entry_cold = if owner_path.is_none()
            && s.provided.is_none()
            && nested.is_empty()
            && s.retained_region == 0
        {
            crate::cold::Cold::NONE
        } else {
            crate::cold::Cold::from_owned(EntryCold {
                owner_path,
                provided: s.provided.clone(),
                nested,
                cold_since: 0,
                cold_at_s: super::cold_age::UNSET,
                retained_region: s.retained_region,
            })
        };
        let meta = match &id {
            EntryKey::Named(name) if named => Some((public_memo_id(name), version)),
            _ => None,
        };
        let (built, key) = Built::new(el, s.scale, region, meta);
        if built.has_retained {
            s.replayed.retained_seen = true;
        }
        let el = built.placeholder(key.clone());
        let entry = Entry {
            id: id.clone(),
            version,
            built,
            key,
            reads: entry_reads,
            cold: entry_cold,
            pass: s.cache.pass,
            virtual_row: current_virtual_row(),
            depth,
            promoted: false,
            commit: s.cache.keep_epoch as u32,
        };
        s.cache.insert_entry(id, entry);
        el
    })
}

fn report_miss_selector(key: &str, selector_id: u64, rev: u64) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ON.get_or_init(|| crate::env::var_os("RUNE_REGION_MISS").is_some()) {
        eprintln!("rune-miss {key} selector {selector_id} r{rev}");
    }
}

/// With `RUNE_REGION_MISS` set, prints what made a memo or region build again: the first read
/// that no longer holds (`state <slot> v<version>` for a [`Tracked`](crate::Tracked) value,
/// `layout <key>`, `caret <key>`, `selection`), or `version` when its version changed. For
/// finding what keeps a region rebuilding.
fn report_miss(key: &str, same_version: bool, same_provided: bool, reads: &Reads, seen: &Seen) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("RUNE_REGION_MISS").is_some()) {
        return;
    }
    if !same_provided {
        return eprintln!("rune-miss {key} provided");
    }
    if !same_version {
        return eprintln!("rune-miss {key} version");
    }
    if let Some(r) = reads.cx.iter().find(|r| !seen.holds(r)) {
        let why = match r {
            Read::Layout(k, _) | Read::LayoutWith(k, _, _) => format!("layout {k}"),
            Read::Caret(k, _) => format!("caret {k}"),
            Read::AnchorPlacement(k, _) => format!("anchor_placement {k}"),
            Read::Selection(_) => "selection".into(),
            Read::FieldSelection(k, _) => format!("field_selection {k}"),
            Read::TouchSelection(_) => "touch_selection".into(),
            Read::WindowSize(_) => "window_size".into(),
            Read::WindowWidth(_) => "window_width".into(),
            Read::WindowHeight(_) => "window_height".into(),
            Read::VisibleViewport(_) => "visible_viewport".into(),
            Read::KeyboardInset => "keyboard_inset".into(),
            Read::KeyboardShift(_) => "keyboard_shift".into(),
            Read::UnoccludedViewportSize(_) => "unoccluded_viewport_size".into(),
            Read::KeyboardResizesViewport(_) => "keyboard_resizes_viewport".into(),
            Read::WindowFocused(_) => "window_focused".into(),
            Read::A11yActive(_) => "a11y_active".into(),
            Read::SystemScreenReader(..) => "system_screen_reader".into(),
            Read::PopupOpen(..) => "popup_menu_fallback_open".into(),
            Read::EdrHeadroom(..) => "edr_headroom".into(),
            Read::ShaderStatus(_, hash, _) => format!("shader_status {hash:#x}"),
            Read::NetworkStatus(..) => "network_status".into(),
            Read::ClockGeneration(..) => "clock_generation".into(),
            Read::ExternalGeneration(..) => "external_generation".into(),
            Read::WallWake(..) => "wall_wake".into(),
            Read::SystemChrome(..) => "system_chrome".into(),
            Read::ShortcutsInhibitStatus(..) => "shortcuts_inhibit_status".into(),
            Read::BlurAllowed(..) => "blur_allowed".into(),
        };
        return eprintln!("rune-miss {key} {why}");
    }
    if let Some(&(state_key, v)) = reads
        .states
        .iter()
        .find(|&&(k, v)| !crate::tracked::key_holds(k, v))
    {
        eprintln!(
            "rune-miss {key} state {} v{}",
            crate::tracked::key_slot(state_key),
            crate::tracked::key_version(v)
        );
    }
}

static DIGEST_SEEDS: std::sync::LazyLock<(
    std::collections::hash_map::RandomState,
    std::collections::hash_map::RandomState,
)> = std::sync::LazyLock::new(|| {
    (
        std::collections::hash_map::RandomState::new(),
        std::collections::hash_map::RandomState::new(),
    )
});

/// Two independent 128-bit-keyed SipHash-1-3 lanes fed in a single traversal of the input.
///
/// Shared with `rune-kit`'s Markdown memoising so a subtree digest hashes each input once in
/// both crates.
#[doc(hidden)]
#[derive(Clone)]
pub struct PairHasher {
    a: std::collections::hash_map::DefaultHasher,
    b: std::collections::hash_map::DefaultHasher,
}

impl PairHasher {
    #[inline]
    pub fn new() -> Self {
        use std::hash::BuildHasher;
        let (sa, sb) = &*DIGEST_SEEDS;
        Self { a: sa.build_hasher(), b: sb.build_hasher() }
    }

    #[inline]
    pub fn finish128(&self) -> (u64, u64) {
        (self.a.finish(), self.b.finish())
    }
}

impl Default for PairHasher {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl Hasher for PairHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.a.finish()
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        self.a.write(bytes);
        self.b.write(bytes);
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.a.write_u8(i);
        self.b.write_u8(i);
    }

    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.a.write_u16(i);
        self.b.write_u16(i);
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.a.write_u32(i);
        self.b.write_u32(i);
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.a.write_u64(i);
        self.b.write_u64(i);
    }

    #[inline]
    fn write_u128(&mut self, i: u128) {
        self.a.write_u128(i);
        self.b.write_u128(i);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.a.write_usize(i);
        self.b.write_usize(i);
    }

    #[inline]
    fn write_i8(&mut self, i: i8) {
        self.a.write_i8(i);
        self.b.write_i8(i);
    }

    #[inline]
    fn write_i16(&mut self, i: i16) {
        self.a.write_i16(i);
        self.b.write_i16(i);
    }

    #[inline]
    fn write_i32(&mut self, i: i32) {
        self.a.write_i32(i);
        self.b.write_i32(i);
    }

    #[inline]
    fn write_i64(&mut self, i: i64) {
        self.a.write_i64(i);
        self.b.write_i64(i);
    }

    #[inline]
    fn write_i128(&mut self, i: i128) {
        self.a.write_i128(i);
        self.b.write_i128(i);
    }

    #[inline]
    fn write_isize(&mut self, i: isize) {
        self.a.write_isize(i);
        self.b.write_isize(i);
    }
}

/// Returns `(scope_hash, virtual_row)` for the active non-verifying memo build scope,
/// matching the exact scope identity used by [`cached`]. Returns `None` outside a view build
/// or during a debug stale-memo verification probe.
#[inline]
#[doc(hidden)]
pub fn build_scope() -> Option<(u64, u64)> {
    build_scope_pass().map(|(_, scope, row)| (scope, row))
}

/// Returns `(pass, scope_hash, virtual_row)` for the active non-verifying memo build scope,
/// matching the exact pass and scope identity used by [`cached`]. Returns `None` outside a
/// view build or during a debug stale-memo verification probe.
#[inline]
#[doc(hidden)]
pub fn build_scope_pass() -> Option<(u64, u64, u64)> {
    SCOPES.with_borrow(|scopes| {
        let s = scopes.last().filter(|s| !s.verifying)?;
        Some((
            s.cache.pass,
            current_scope_hash(&s.path, s.retained_region),
            current_virtual_row(),
        ))
    })
}

#[doc(hidden)]
pub fn digest(input: &(impl Hash + ?Sized)) -> (u64, u64) {
    let mut h = PairHasher::new();
    input.hash(&mut h);
    h.finish128()
}

/// Caches a pure-data subtree by a 128-bit [`digest`] and its occurrence ordinal in the
/// current view pass (or `virtual_rows` row), preserving `el.key` (`None` when unkeyed).
#[inline]
#[doc(hidden)]
pub fn cached(digest: (u64, u64), build: impl FnOnce() -> El) -> El {
    let mut build = Some(build);
    cached_inner(digest, &mut || build.take().expect("cached builds once")())
}

fn cached_inner((h1, h2): (u64, u64), build: &mut dyn FnMut() -> El) -> El {
    let (id, version) = match prepare_step(StepKey::Digest { h1, h2 }) {
        PrepStep::Reuse(built, key) => return built.placeholder(key),
        PrepStep::Plain => {
            #[cfg(debug_assertions)]
            let _frame = super::verify::push_digest_frame(h1, h2);
            return build();
        }
        PrepStep::Build { id, version, .. } => (id, version),
    };
    let el = {
        let _paused = crate::tracked::Paused::new();
        build()
    };
    finish_build(el, id, version, true, false, false, None)
}

#[cfg(test)]
#[path = "lazy_vrow_tests.rs"]
mod lazy_vrow_tests;

#[cfg(test)]
mod pair_hasher_tests {
    use std::hash::Hasher;

    use super::PairHasher;

    #[test]
    fn integer_writes_forward_to_both_lanes_matching_ne_bytes() {
        macro_rules! check {
            ($method:ident, $a:expr, $b:expr) => {{
                let (va, vb) = ($a, $b);
                let (mut ha, mut hb, mut hc) =
                    (PairHasher::new(), PairHasher::default(), PairHasher::new());
                ha.$method(va);
                hb.write(&va.to_ne_bytes());
                hc.$method(vb);
                assert_eq!(ha.finish128(), hb.finish128(), stringify!($method));
                assert_eq!(ha.finish(), ha.finish128().0, stringify!($method));
                assert_ne!(ha.finish128(), hc.finish128(), stringify!($method));
            }};
        }
        check!(write_u8, 0x5au8, 0xa5u8);
        check!(write_u16, 0x1234u16, 0x4321u16);
        check!(write_u32, 0x1234_5678u32, 0x8765_4321u32);
        check!(write_u64, 0x0123_4567_89ab_cdefu64, 0xfedc_ba98_7654_3210u64);
        check!(write_u128, 0x0123_4567_89ab_cdef_fedc_ba98_7654_3210u128, 1u128);
        check!(write_usize, 0x1234usize, 0x5678usize);
        check!(write_i8, -42i8, 42i8);
        check!(write_i16, -1234i16, 1234i16);
        check!(write_i32, -0x1234_5678i32, 0x1234_5678i32);
        check!(write_i64, -0x0123_4567_89ab_cdefi64, 0x0123_4567_89ab_cdefi64);
        check!(write_i128, -99i128, 99i128);
        check!(write_isize, -777isize, 777isize);

        let (mut seq, mut raw) = (PairHasher::new(), PairHasher::new());
        seq.write_u8(7);
        seq.write_u16(0x0203);
        seq.write_i32(-19);
        seq.write_u64(0xdead_beef_cafe_babe);
        seq.write_usize(99);
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&7u8.to_ne_bytes());
        bytes.extend_from_slice(&0x0203u16.to_ne_bytes());
        bytes.extend_from_slice(&(-19i32).to_ne_bytes());
        bytes.extend_from_slice(&0xdead_beef_cafe_babeu64.to_ne_bytes());
        bytes.extend_from_slice(&99usize.to_ne_bytes());
        raw.write(&bytes);
        assert_eq!(seq.finish128(), raw.finish128());
    }

    #[test]
    fn clone_preserves_prefix_and_diverges_independently() {
        let mut prefix = PairHasher::new();
        prefix.write(b"shared-prefix");
        prefix.write_u64(0x1234_5678_9abc_def0);

        let mut left = prefix.clone();
        left.write(b":left");
        let mut right = prefix.clone();
        right.write(b":right");

        let mut fresh_left = PairHasher::new();
        fresh_left.write(b"shared-prefix");
        fresh_left.write_u64(0x1234_5678_9abc_def0);
        fresh_left.write(b":left");

        let mut fresh_right = PairHasher::new();
        fresh_right.write(b"shared-prefix");
        fresh_right.write_u64(0x1234_5678_9abc_def0);
        fresh_right.write(b":right");

        assert_eq!(left.finish128(), fresh_left.finish128());
        assert_eq!(right.finish128(), fresh_right.finish128());
        assert_ne!(left.finish128(), right.finish128());
        assert_ne!(prefix.finish128(), left.finish128());
    }
}
