//! Rest-hooked thread-local scratch pool for SVG compilation (`XmlDoc`, XML parser stacks,
//! `DefsTable` with SipHash-preserving recycled `String` keys, and `CompileEngine` buffers).
//!
//! All pooled buffers are strictly `'static` and cleared before reuse and on return. Active trim
//! hooks shrink retained capacity down to [`TRIM_CAPS`]; thread rest hooks drop the parked scratch
//! to `None` (zero retained scratch-buffer capacity, excluding Android's boxed TLS slot storage in
//! `crates/rune-core/src/tls/bank.rs`).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{BuildHasher, Hash};

use rune_core::rest_hooks::{hash_usable_cap, register_thread_rest_hook, register_thread_trim_hook};
use rune_core::tls::thread_local;

use crate::css::{CssScratch, Stylesheet};
use crate::geom::Transform;
use crate::limits::{CompileBudget, SvgError, SvgOptions, decompress_svgz};
use crate::xml::{NodeId, PreserveAspectRatio, ViewBox, XmlParseScratch, resolve_root_viewport, view_box_transform};

use super::resources::{OwnedDoc, ResourceGuard};
use super::walk::{CmdSink, WalkTask, compile_tree_with};
use super::{CompileOptions, CompiledSvg};

/// Maximum recycled [`OwnedDoc`] bundles, command sinks, and `DefsTable::ids` `String` keys kept.
pub(crate) const MAX_SPARE_DOCS: usize = 4;
pub(crate) const MAX_SPARE_SINKS: usize = 4;
pub(crate) const MAX_SPARE_ID_KEYS: usize = 256;

/// Retained capacity bounds enforced on steady-state guard park and active-trim hooks.
#[derive(Clone, Copy)]
pub(super) struct ScratchCaps {
    pub(super) max_bytes: usize,
    pub(super) max_entries: usize,
    pub(super) max_map_entries: usize,
    pub(super) max_spare_docs: usize,
    pub(super) max_spare_sinks: usize,
    pub(super) max_spare_id_keys: usize,
    pub(super) max_id_key_bytes: usize,
}

pub(super) const STEADY_CAPS: ScratchCaps = ScratchCaps {
    max_bytes: 64 * 1024, max_entries: 1024, max_map_entries: 224,
    max_spare_docs: MAX_SPARE_DOCS, max_spare_sinks: MAX_SPARE_SINKS,
    max_spare_id_keys: MAX_SPARE_ID_KEYS, max_id_key_bytes: 128,
};
pub(super) const TRIM_CAPS: ScratchCaps = ScratchCaps {
    max_bytes: 8 * 1024, max_entries: 128, max_map_entries: 28,
    max_spare_docs: 1, max_spare_sinks: 1,
    max_spare_id_keys: 32, max_id_key_bytes: 64,
};

const _: () = assert!(
    TRIM_CAPS.max_bytes <= STEADY_CAPS.max_bytes
        && TRIM_CAPS.max_entries <= STEADY_CAPS.max_entries
        && TRIM_CAPS.max_map_entries <= STEADY_CAPS.max_map_entries
        && TRIM_CAPS.max_spare_docs <= STEADY_CAPS.max_spare_docs
        && TRIM_CAPS.max_spare_sinks <= STEADY_CAPS.max_spare_sinks
        && TRIM_CAPS.max_spare_id_keys <= STEADY_CAPS.max_spare_id_keys
        && TRIM_CAPS.max_id_key_bytes <= STEADY_CAPS.max_id_key_bytes
);

/// Clears `vec` and caps retained capacity at `max_cap`, resetting to `Vec::new()` if needed.
pub(crate) fn cap_vec<T>(vec: &mut Vec<T>, max_cap: usize) -> usize {
    vec.clear();
    if vec.capacity() > max_cap {
        vec.shrink_to(max_cap);
        if vec.capacity() > max_cap { *vec = Vec::new(); }
    }
    vec.capacity()
}

/// Clears `s` and caps retained capacity at `max_cap`, resetting to `String::new()` if needed.
pub(crate) fn cap_string(s: &mut String, max_cap: usize) -> usize {
    s.clear();
    if s.capacity() > max_cap {
        s.shrink_to(max_cap);
        if s.capacity() > max_cap { *s = String::new(); }
    }
    s.capacity()
}

/// Clears `map` and caps retained capacity at `hash_usable_cap(max_cap)`.
pub(crate) fn cap_hashmap<K: Eq + Hash, V, S: BuildHasher + Default>(
    map: &mut HashMap<K, V, S>, max_cap: usize,
) -> usize {
    map.clear();
    let limit = hash_usable_cap(max_cap);
    if map.capacity() > limit {
        map.shrink_to(max_cap);
        if map.capacity() > limit { *map = HashMap::default(); }
    }
    map.capacity()
}

fn trim_front<T>(vec: &mut Vec<T>, max_len: usize) {
    let excess = vec.len().saturating_sub(max_len);
    if excess > 0 { vec.drain(..excess); }
}

fn cap_vec_retained<T>(vec: &mut Vec<T>, max_cap: usize) -> usize {
    trim_front(vec, max_cap);
    if vec.capacity() > max_cap {
        vec.shrink_to(max_cap);
        if vec.capacity() > max_cap { vec.clear(); *vec = Vec::new(); }
    }
    vec.capacity()
}

/// Per-thread `'static` scratch buffers reused across SVG compilations.
#[derive(Default)]
pub(crate) struct SvgCompileScratch {
    pub(super) xml: XmlParseScratch,
    pub(super) spare_id_keys: Vec<String>,
    pub(super) docs: Vec<OwnedDoc>,
    pub(super) spare_docs: Vec<OwnedDoc>,
    pub(super) sinks: Vec<CmdSink>,
    pub(super) spare_sinks: Vec<CmdSink>,
    pub(super) guard: ResourceGuard,
    pub(super) tasks: Vec<WalkTask>,
    pub(super) ancestors: Vec<NodeId>,
    pub(super) use_cycle: Vec<NodeId>,
    pub(super) css_scratch: CssScratch,
}

impl SvgCompileScratch {
    pub(super) fn take_doc(&mut self) -> OwnedDoc { self.spare_docs.pop().unwrap_or_default() }
    pub(super) fn take_sink(&mut self) -> CmdSink { self.spare_sinks.pop().unwrap_or_else(CmdSink::new) }

    pub(super) fn recycle_doc(&mut self, mut doc: OwnedDoc) {
        doc.clear(&mut self.spare_id_keys, MAX_SPARE_ID_KEYS);
        if self.spare_docs.len() < MAX_SPARE_DOCS { self.spare_docs.push(doc); }
    }

    /// Drains active docs/sinks into bounded spare lists (keeping `docs[0]` on top of `spare_docs`
    /// for root reuse) and clears all remaining scratch buffers.
    pub(super) fn recycle_active(&mut self) {
        let start = self.spare_docs.len();
        for mut doc in self.docs.drain(..) {
            doc.clear(&mut self.spare_id_keys, MAX_SPARE_ID_KEYS);
            if self.spare_docs.len() < MAX_SPARE_DOCS { self.spare_docs.push(doc); }
        }
        self.spare_docs[start..].reverse();
        for mut sink in self.sinks.drain(..) {
            sink.clear();
            if self.spare_sinks.len() < MAX_SPARE_SINKS { self.spare_sinks.push(sink); }
        }
        self.guard.clear();
        self.tasks.clear();
        self.ancestors.clear();
        self.use_cycle.clear();
        self.css_scratch.clear();
        self.xml.clear();
    }

    pub(super) fn clear_and_cap(&mut self, caps: ScratchCaps) -> bool {
        self.recycle_active();
        trim_front(&mut self.spare_docs, caps.max_spare_docs);
        self.spare_docs.retain_mut(|d| {
            d.clear_and_cap(&mut self.spare_id_keys, caps.max_spare_id_keys, caps.max_bytes, caps.max_entries, caps.max_map_entries)
        });
        trim_front(&mut self.spare_sinks, caps.max_spare_sinks);
        self.spare_sinks.retain_mut(|s| s.clear_and_cap(caps.max_entries));
        self.spare_id_keys.retain_mut(|k| cap_string(k, caps.max_id_key_bytes) > 0);
        let kept = cap_vec_retained(&mut self.spare_docs, caps.max_spare_docs)
            | cap_vec_retained(&mut self.spare_sinks, caps.max_spare_sinks)
            | cap_vec_retained(&mut self.spare_id_keys, caps.max_spare_id_keys)
            | cap_vec(&mut self.docs, caps.max_spare_docs.saturating_add(1))
            | cap_vec(&mut self.sinks, caps.max_spare_sinks.saturating_add(1))
            | self.guard.clear_and_cap(caps.max_entries)
            | cap_vec(&mut self.tasks, caps.max_entries)
            | cap_vec(&mut self.ancestors, caps.max_entries)
            | cap_vec(&mut self.use_cycle, caps.max_entries)
            | usize::from(self.xml.clear_and_cap(caps.max_bytes, caps.max_entries))
            | usize::from(self.css_scratch.clear_and_cap(caps.max_bytes, caps.max_entries));
        kept > 0
    }
}

thread_local! {
    pub(super) static COMPILE_SCRATCH: RefCell<Option<SvgCompileScratch>> = const { RefCell::new(None) };
    pub(super) static COMPILE_REST_EPOCH: Cell<u64> = const { Cell::new(0) };
    pub(super) static COMPILE_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn take_parked() -> Option<SvgCompileScratch> {
    COMPILE_SCRATCH.try_with(|c| c.try_borrow_mut().ok().and_then(|mut s| s.take())).ok().flatten()
}

fn park_scratch(scratch: SvgCompileScratch, expected_epoch: u64) {
    let stale = expected_epoch.wrapping_add(1);
    let mut incoming = Some(scratch);
    COMPILE_SCRATCH.try_with(|cell| {
        if let Ok(mut slot) = cell.try_borrow_mut()
            && slot.is_none()
            && COMPILE_REST_EPOCH.try_with(Cell::get).unwrap_or(stale) == expected_epoch
        {
            *slot = incoming.take();
        }
    }).ok();
    drop(incoming);
}

fn trim_compile_scratch() {
    let epoch = COMPILE_REST_EPOCH
        .try_with(|e| { let next = e.get().wrapping_add(1); e.set(next); next })
        .ok();
    let Some(mut scratch) = take_parked() else { return };
    if let Some(epoch) = epoch && scratch.clear_and_cap(TRIM_CAPS) {
        park_scratch(scratch, epoch);
    }
}

fn release_compile_scratch() {
    COMPILE_REST_EPOCH.try_with(|e| e.set(e.get().wrapping_add(1))).ok();
    drop(take_parked());
}

#[cold]
#[inline(never)]
fn register_hooks() {
    register_thread_trim_hook(trim_compile_scratch);
    register_thread_rest_hook(release_compile_scratch);
}

/// RAII checkout guard carrying `rest_epoch` so buffers checked out before a trim or rest hook
/// (or during panic unwind) are discarded instead of repopulating TLS.
pub(crate) struct SvgCompileScratchGuard {
    pub(crate) scratch: SvgCompileScratch,
    rest_epoch: u64,
}

impl SvgCompileScratchGuard {
    pub(crate) fn checkout() -> Self {
        if !COMPILE_HOOKS_REGISTERED.try_with(|f| f.replace(true)).unwrap_or(true) {
            register_hooks();
        }
        let rest_epoch = COMPILE_REST_EPOCH.try_with(Cell::get).unwrap_or(0);
        let mut scratch = take_parked().unwrap_or_default();
        scratch.recycle_active();
        Self { scratch, rest_epoch }
    }
}

impl Drop for SvgCompileScratchGuard {
    fn drop(&mut self) {
        if std::thread::panicking() { return; }
        let stale = self.rest_epoch.wrapping_add(1);
        if COMPILE_REST_EPOCH.try_with(Cell::get).unwrap_or(stale) != self.rest_epoch { return; }
        let mut scratch = std::mem::take(&mut self.scratch);
        if scratch.clear_and_cap(STEADY_CAPS) { park_scratch(scratch, self.rest_epoch); }
    }
}

pub(super) fn compile_doc(
    text: &str, fragment_vb: Option<ViewBox>, options: &SvgOptions,
    budget: &mut CompileBudget, scratch: &mut SvgCompileScratch,
) -> Result<CompiledSvg, SvgError> {
    let mut owned = scratch.take_doc();
    let prep = (|| -> Result<([f32; 2], Option<ViewBox>, PreserveAspectRatio), SvgError> {
        owned.doc.parse_into_reused(text, budget, fragment_vb.is_some(), &mut scratch.xml)?;
        let viewport = match fragment_vb {
            Some(vb) => { owned.doc.unwrap_single_svg_root(); ([vb.w, vb.h], Some(vb), PreserveAspectRatio::default()) }
            None => resolve_root_viewport(&owned.doc)?,
        };
        owned.sheet = Stylesheet::from_doc(&owned.doc, budget)?;
        owned.defs.populate_from(&owned.doc, &mut scratch.spare_id_keys, MAX_SPARE_ID_KEYS);
        Ok(viewport)
    })();
    let (intrinsic, vb, par) = match prep {
        Ok(v) => v,
        Err(err) => { scratch.recycle_doc(owned); return Err(err); }
    };
    let root_vb_tf = vb.map_or(Transform::IDENTITY, |v| view_box_transform(v, 0.0, 0.0, intrinsic[0], intrinsic[1], par));
    let viewport_size = vb.map_or(intrinsic, |v| [v.w, v.h]);
    owned.root_vp = viewport_size;
    #[cfg(feature = "animated")]
    let anim = match crate::anim::maybe_build_animated_doc(&owned, viewport_size, options, budget) {
        Ok(a) => a,
        Err(err) => { scratch.recycle_doc(owned); return Err(err); }
    };
    let (cmds, dropped_text) = compile_tree_with(owned, scratch, Transform::IDENTITY, viewport_size, options, budget)?;
    let default_stroke_scale = if options.stroke_scale.is_finite() && options.stroke_scale > 0.0 { options.stroke_scale } else { 1.0 };
    Ok(CompiledSvg {
        intrinsic, viewport_size, root_vb_tf, root_view_box: vb, root_par: par,
        default_current_color: options.current_color, default_stroke_scale,
        cmds, budget_snapshot: budget.clone(), dropped_text,
        #[cfg(feature = "animated")]
        anim,
    })
}

pub(super) fn compile_svg_at_depth(
    bytes: &[u8], options: &SvgOptions, budget: &mut CompileBudget,
) -> Result<CompiledSvg, SvgError> {
    if bytes.len() > budget.max_bytes { return Err(SvgError::new("SVG is too large")); }
    let unzipped;
    let raw = if bytes.starts_with(&[0x1f, 0x8b]) {
        unzipped = decompress_svgz(bytes, budget.max_bytes)?;
        unzipped.as_slice()
    } else {
        bytes
    };
    let text = std::str::from_utf8(raw).map_err(|_| SvgError::new("SVG is not UTF-8"))?;
    let mut guard = SvgCompileScratchGuard::checkout();
    compile_doc(text, None, options, budget, &mut guard.scratch)
}

pub(super) fn compile_fragment(
    body: &str, default_view_box: [f32; 4], opts: &CompileOptions,
) -> Result<CompiledSvg, SvgError> {
    if body.len() > opts.budget.max_bytes { return Err(SvgError::new("SVG is too large")); }
    let [x, y, w, h] = default_view_box;
    if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return Err(SvgError::new("invalid icon viewBox"));
    }
    let mut budget = opts.budget.clone();
    let mut guard = SvgCompileScratchGuard::checkout();
    compile_doc(body, Some(ViewBox { x, y, w, h }), opts, &mut budget, &mut guard.scratch)
}
