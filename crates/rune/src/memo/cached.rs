//! Cache lookup, hit recording, two-phase selector dep validation, build completion, and
//! pure-data subtree caching by 128-bit digest ([`PairHasher`], [`digest`], [`cached`]).

use std::fmt::Write;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use crate::El;

use super::reads::{DepScratch, Read, Reads, Replayed, Seen, dedup_deps, dedup_states, note_reads};
use super::{
    Built, Entry, MemoCache, SCOPES, Scope, hash_of, keep_nested_rows, provided, retention,
};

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
    replayed: &mut Replayed,
    reads: &mut [Reads],
    nested_stack: &mut [Vec<Rc<str>>],
    nested_scratch: &mut Vec<(Rc<str>, u64)>,
    pass: u64,
    virtual_row: u64,
    retained_region: u64,
) -> (Rc<Built>, Option<String>) {
    e.pass = pass;
    retention::revive_entry(gauges, e);
    e.virtual_row = virtual_row;
    e.retained_region = retained_region;
    e.reads.replay_cx(replayed);
    if e.built.has_retained {
        replayed.retained_seen = true;
    }
    note_reads(
        reads,
        &e.reads.cx,
        &e.reads.states,
        &e.reads.deps,
        &e.reads.deferred,
    );
    if let Some(parent) = nested_stack.last_mut() {
        parent.push(e.id.clone());
    }
    if !e.nested.is_empty() {
        nested_scratch.extend(e.nested.iter().map(|id| (id.clone(), virtual_row)));
    }
    (e.built.clone(), e.key.clone())
}

fn finish_hit(cache: &mut MemoCache, pass: u64) {
    cache.hits = cache.hits.wrapping_add(1);
    if !cache.nested_scratch.is_empty() {
        let mut scratch = std::mem::take(&mut cache.nested_scratch);
        keep_nested_rows(cache, &mut scratch, pass);
        cache.nested_scratch = scratch;
    }
}

fn finish_entry_reuse(
    s: &mut Scope,
    name: &str,
    built_id: u64,
    version: u64,
    pass: u64,
) -> Option<(Rc<Built>, Option<String>)> {
    let e = s.cache.entries.get_mut(name)?;
    if e.pass == pass
        || e.built.id != built_id
        || e.version != version
        || !provided::ids_eq(&e.provided, &s.provided)
        || !e.reads.holds_sync(Some(&s.seen))
    {
        return None;
    }
    let out = record_hit_on_entry(
        e,
        &mut s.cache.gauges,
        &mut s.replayed,
        &mut s.reads,
        &mut s.nested,
        &mut s.cache.nested_scratch,
        pass,
        s.virtual_row,
        s.retained_region,
    );
    finish_hit(&mut s.cache, pass);
    Some(out)
}

pub(super) enum StepKey<'a> {
    Named { key: &'a str, raw_version: u64 },
    Digest { h1: u64, h2: u64 },
}

pub(super) enum PrepStep {
    Reuse(Rc<Built>, Option<String>),
    Build {
        id: Rc<str>,
        version: u64,
        store: bool,
    },
    Plain,
}

fn push_build_frame(s: &mut Scope, id: &Rc<str>) {
    if let Some(parent) = s.nested.last_mut() {
        parent.push(id.clone());
    }
    s.path.push(id.clone());
    s.nested.push(Vec::new());
    s.reads.push(Reads::default());
}

/// Writes the active nesting prefix (`<parent>/` or `\0r<region>/`) into `scratch`; returns
/// `true` when a prefix was written. `public_memo_id` strips `\0`-prefixed segments.
fn write_scope_prefix(
    scratch: &mut String,
    path: &[Rc<str>],
    retained_region: u64,
    extra: usize,
) -> bool {
    scratch.clear();
    if let Some(p) = path.last() {
        scratch.reserve(p.len() + 1 + extra);
        scratch.push_str(p);
        scratch.push('/');
        true
    } else if retained_region != 0 {
        write!(scratch, "\0r{retained_region}/").ok();
        true
    } else {
        false
    }
}

#[inline(never)]
pub(super) fn prepare_step(step_key: StepKey<'_>) -> PrepStep {
    let version_for = |env: u64| match step_key {
        StepKey::Named { raw_version, .. } => hash_of(&(raw_version, env)),
        StepKey::Digest { h1, h2 } => hash_of(&(h1, h2, env)),
    };
    let report_key = match step_key {
        StepKey::Named { key, .. } => Some(key),
        StepKey::Digest { .. } => None,
    };
    let mut deps = DepScratch::Empty;
    let first = SCOPES.with_borrow_mut(|scopes| {
        let Some(s) = scopes.last_mut().filter(|s| !s.verifying) else {
            return Ok(PrepStep::Plain);
        };
        let version = version_for(s.env);
        let name: &str = match step_key {
            StepKey::Named { key, .. } => {
                if write_scope_prefix(
                    &mut s.cache.id_scratch,
                    &s.path,
                    s.retained_region,
                    key.len(),
                ) {
                    s.cache.id_scratch.push_str(key);
                    &s.cache.id_scratch
                } else {
                    key
                }
            }
            StepKey::Digest { h1, h2 } => {
                let occ = *s
                    .cache
                    .pure_counts
                    .entry((s.virtual_row, h1, h2))
                    .and_modify(|c| *c += 1)
                    .or_insert(0);
                write_scope_prefix(&mut s.cache.id_scratch, &s.path, s.retained_region, 0);
                write!(
                    s.cache.id_scratch,
                    "\0{}:{h1:016x}:{h2:016x}:{occ}",
                    s.virtual_row
                )
                .ok();
                s.cache.id_scratch.as_str()
            }
        };
        let pass = s.cache.pass;
        let mut store = true;
        let mut validate: Option<(Rc<str>, u64)> = None;
        let mut reused: Option<(Rc<Built>, Option<String>)> = None;
        if let Some(e) = s.cache.entries.get_mut(name) {
            if e.pass == pass {
                if report_key.is_some() {
                    store = false;
                }
            } else {
                let same_version = e.version == version;
                let same_provided = (same_version || report_key.is_some())
                    && provided::ids_eq(&e.provided, &s.provided);
                if let Some(key) = report_key {
                    report_miss(key, same_version, same_provided, &e.reads, &s.seen);
                }
                if same_version && same_provided && e.reads.holds_sync(Some(&s.seen)) {
                    match e.reads.check_deps_inline() {
                        crate::tracked::DepsCheck::Hold => {
                            // Single-lookup, zero-allocation fast path (also handles clean `Selector<T>` deps).
                            reused = Some(record_hit_on_entry(
                                e,
                                &mut s.cache.gauges,
                                &mut s.replayed,
                                &mut s.reads,
                                &mut s.nested,
                                &mut s.cache.nested_scratch,
                                pass,
                                s.virtual_row,
                                s.retained_region,
                            ));
                        }
                        crate::tracked::DepsCheck::Missed(dep_id, rev) => {
                            if let Some(key) = report_key {
                                report_miss_selector(key, dep_id, rev);
                            }
                        }
                        crate::tracked::DepsCheck::NeedsPull => {
                            e.reads.collect_deps(&mut deps);
                            validate = Some((e.id.clone(), e.built.id));
                        }
                    }
                }
            }
        }
        if let Some((built, key)) = reused {
            finish_hit(&mut s.cache, pass);
            return Ok(PrepStep::Reuse(built, key));
        }
        if let Some((id, built_id)) = validate {
            #[cfg(test)]
            {
                s.cache.dep_pull_validations += 1;
            }
            return Err((id, built_id));
        }
        let id: Rc<str> = name.into();
        push_build_frame(s, &id);
        Ok(PrepStep::Build { id, version, store })
    });
    match first {
        Ok(step) => step,
        Err((id, built_id)) => {
            // Pull-validate `Selector` dependencies outside the `SCOPES` borrow so selector
            // computations can never collide with TLS memo state.
            let missed_dep = deps.find_missed();
            drop(deps);
            if let (Some(key), Some((dep_id, rev))) = (report_key, missed_dep) {
                report_miss_selector(key, dep_id, rev);
            }
            SCOPES.with_borrow_mut(|scopes| {
                let Some(s) = scopes.last_mut().filter(|s| !s.verifying) else {
                    return PrepStep::Plain;
                };
                let version = version_for(s.env);
                let pass = s.cache.pass;
                if missed_dep.is_none()
                    && let Some((built, key)) = finish_entry_reuse(s, &id, built_id, version, pass)
                {
                    return PrepStep::Reuse(built, key);
                }
                let store =
                    report_key.is_none() || s.cache.entries.get(&id).is_none_or(|e| e.pass != pass);
                push_build_frame(s, &id);
                PrepStep::Build { id, version, store }
            })
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn finish_build(
    el: El,
    id: Rc<str>,
    version: u64,
    store: bool,
    region: bool,
    named: bool,
    states: Vec<(u64, u64)>,
    deps: Vec<crate::tracked::RecordedDep>,
) -> El {
    SCOPES.with_borrow_mut(|scopes| {
        let Some(s) = scopes.last_mut() else {
            return el;
        };
        s.path.pop();
        let nested = s.nested.pop().unwrap_or_default();
        let mut reads = s.reads.pop().unwrap_or_default();
        if !states.is_empty() {
            reads.states.extend(states);
        }
        dedup_states(&mut reads.states);
        if !deps.is_empty() {
            reads.deps.extend(deps);
        }
        dedup_deps(&mut reads.deps);
        note_reads(
            &mut s.reads,
            &reads.cx,
            &reads.states,
            &reads.deps,
            &reads.deferred,
        );
        s.cache.misses = s.cache.misses.wrapping_add(1);
        #[cfg(test)]
        {
            s.cache.builds += 1;
        }
        if !store {
            return el;
        }
        let meta = named.then(|| (public_memo_id(&id), version));
        let (built, key) = Built::new(el, s.scale, region, meta);
        if built.has_retained {
            s.replayed.retained_seen = true;
        }
        let el = built.placeholder(key.clone());
        let entry = Entry {
            id: id.clone(),
            version,
            provided: s.provided.clone(),
            built,
            key,
            reads,
            nested,
            pass: s.cache.pass,
            cold_since: 0,
            #[cfg(not(target_arch = "wasm32"))]
            cold_at_s: super::cold_age::UNSET,
            virtual_row: s.virtual_row,
            retained_region: s.retained_region,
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
            Read::WindowSize(_) => "window_size".into(),
            Read::VisibleViewport(_) => "visible_viewport".into(),
            Read::UnoccludedViewportSize(_) => "unoccluded_viewport_size".into(),
            Read::KeyboardResizesViewport(_) => "keyboard_resizes_viewport".into(),
            Read::PopupOpen(..) => "popup_menu_fallback_open".into(),
            Read::EdrHeadroom(..) => "edr_headroom".into(),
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
pub struct PairHasher {
    a: std::collections::hash_map::DefaultHasher,
    b: std::collections::hash_map::DefaultHasher,
}

impl PairHasher {
    #[inline]
    pub fn new() -> Self {
        use std::hash::BuildHasher;
        let (sa, sb) = &*DIGEST_SEEDS;
        Self {
            a: sa.build_hasher(),
            b: sb.build_hasher(),
        }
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
        PrepStep::Plain => return build(),
        PrepStep::Build { id, version, .. } => (id, version),
    };
    let el = {
        let _paused = crate::tracked::Paused::new();
        build()
    };
    finish_build(el, id, version, true, false, false, Vec::new(), Vec::new())
}
