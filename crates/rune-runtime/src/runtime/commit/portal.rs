//! Same-window inline portal relocation, diagnostics, and split-tree owner/escape-band helpers.
//!
//! Runs inside [`Measurement::build_tree`] after virtual list windowing and before flattening:
//! checks the per-thread `portal_gen` counter in `O(1)` (skipping any commit that built no
//! [`El::portal`](crate::El::portal) and hit no portal-bearing memo), then extracts portal
//! attachments in one linear DFS pre-order pass using a single reusable `path_buf`, resolves each
//! against the live [`El::overlay_target`](crate::El::overlay_target) hosts in the same window
//! (excluding targets nested inside the extracted portal itself so self-cycles are impossible),
//! and attaches each portal root once into its target (or the window's root layer with a
//! deduplicated diagnostic warning when no matching target exists).

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use super::measure::scratch::{
    ScratchBuf, ScratchGuard, ScratchSlot, clear_shrink_map, clear_shrink_string, map_cap_bytes,
    rest_slot, take_slot, trim_slot, vec_cap_bytes,
};
use crate::runtime::rest::shrink_clear;

use rune_motion::Spring;

use super::path::{portal_prefix, push_portal_root, push_segment};
use super::*;
use crate::el::portal::PortalFlags;
use crate::el::portal::{overlay_target_gen, portal_gen, scan_portal_flags};
use crate::el::{ElFlags, EscapeBand, Flow, OverlayTarget, PortalMeta, PortalSlot};

/// Maximum retained portal warning strings / deduplication keys per window.
#[doc(hidden)] pub const MAX_PORTAL_WARNINGS: usize = 64;

/// Maximum nested portal relocation rounds per commit before falling back safely to root.
const MAX_PORTAL_DEPTH: usize = 16;

/// Bounded per-window diagnostic state for missing, empty, duplicate, or cyclic [`OverlayTarget`]s.
#[derive(Default)]
#[doc(hidden)] pub struct PortalWarnings {
    /// Warnings produced during the most recent committing pass.
    current: Vec<String>,
    /// Bounded deduplication set of already-printed warning keys so repeated frames do not spam stderr.
    printed: HashSet<String>,
    /// Number of commits that actually ran a tree relocation scan (for `O(1)` fast-path tests).
    #[cfg(any(test, feature = "test-helpers"))]
    scans: u64,
}

impl PortalWarnings {
    #[inline]
    #[doc(hidden)] pub fn begin_commit(&mut self) {
        self.current.clear();
    }

    #[doc(hidden)] pub fn warn(&mut self, key: String, message: String) {
        // Print first so `message` can move into `current` instead of being cloned.
        if self.printed.len() < MAX_PORTAL_WARNINGS && self.printed.insert(key) {
            eprintln!("{message}");
        }
        if self.current.len() < MAX_PORTAL_WARNINGS
            && !self.current.iter().any(|existing| existing == &message)
        {
            self.current.push(message);
        }
    }

    #[inline]
    #[doc(hidden)] pub fn warnings(&self) -> &[String] {
        &self.current
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn scans(&self) -> u64 {
        self.scans
    }

    #[doc(hidden)] pub fn rest(&mut self) {
        crate::runtime::rest::shrink_vec(&mut self.current, 8);
        crate::runtime::rest::shrink_set(&mut self.printed, 16);
    }
}

#[derive(Clone)]
struct AuthorCtx {
    hidden: bool,
    #[doc(hidden)] pub inert: bool,
    #[doc(hidden)] pub disabled: bool,
    selection_off: bool,
    freeze_while_selected: bool,
    in_secure: bool,
    group: Option<Rc<str>>,
    #[doc(hidden)] pub flow: Flow,
    directed: bool,
    lang: Option<crate::text::Language>, lang_set: bool,
    font_synthesis: Option<crate::text::FontSynthesis>, calibrate_baseline: Option<bool>,
    #[doc(hidden)] pub instant_changes: bool,
    instant_entrances: bool,
    trace_namespace: Option<(&'static str, &'static str)>,
    motion: Option<Spring>,
}

impl Default for AuthorCtx {
    fn default() -> Self {
        Self {
            hidden: false,
            inert: false,
            disabled: false,
            selection_off: false,
            freeze_while_selected: false,
            in_secure: false,
            group: None,
            flow: Flow::Ltr,
            directed: false,
            lang: None, lang_set: false, font_synthesis: None, calibrate_baseline: None,
            instant_changes: false,
            instant_entrances: false,
            trace_namespace: None,
            motion: None,
        }
    }
}

struct ExtractedPortal {
    #[doc(hidden)] pub target: OverlayTarget,
    content: El,
    owner_path: Rc<str>,
    #[doc(hidden)] pub slot: PortalSlot,
    ctx: AuthorCtx,
}

struct TargetHost {
    cursor: Vec<usize>,
    #[doc(hidden)] pub escape_band: Option<EscapeBand>,
}

fn collect_portals(
    root: &mut El,
    path_buf: &mut String,
    index: usize,
    ctx: &AuthorCtx,
    warnings: &mut Option<&mut PortalWarnings>,
    out: &mut Vec<ExtractedPortal>,
) {
    enum Step<'a> { Enter(&'a mut El, usize, AuthorCtx), Exit(usize, Option<String>) }
    let mut stack = vec![Step::Enter(root, index, ctx.clone())];
    while let Some(step) = stack.pop() {
    let (el, index, ctx) = match step {
        Step::Enter(el, index, ctx) => (el, index, ctx),
        Step::Exit(_, Some(saved)) => { *path_buf = saved; continue; }
        Step::Exit(prev_len, None) => { path_buf.truncate(prev_len); continue; }
    };
    let prev_len = path_buf.len();
    let (saved_path, base_ctx) = if let Some(meta) = el
        .cold
        .get()
        .and_then(|c| c.portal.as_deref())
        .and_then(|p| p.meta.as_ref())
    {
        let saved = std::mem::take(path_buf);
        push_portal_root(path_buf, &meta.owner_path, meta.slot, el.key.as_deref());
        let base_in_secure = meta.owner_in_secure() || ctx.in_secure;
        let base_hidden = meta.owner_hidden() || ctx.hidden;
        let b = AuthorCtx {
            hidden: base_hidden,
            inert: base_hidden || meta.owner_inert() || ctx.inert,
            disabled: ctx.disabled,
            selection_off: meta.owner_selection_off() || ctx.selection_off,
            freeze_while_selected: !base_in_secure
                && (meta.owner_freeze_while_selected() || ctx.freeze_while_selected),
            in_secure: base_in_secure,
            group: ctx.group.clone(),
            flow: if meta.owner_directed() { meta.owner_flow } else { ctx.flow },
            directed: meta.owner_directed() || ctx.directed,
            lang: if meta.owner_lang_set() { meta.owner_lang } else { ctx.lang },
            lang_set: meta.owner_lang_set() || ctx.lang_set, font_synthesis: meta.owner_font_synthesis().or(ctx.font_synthesis), calibrate_baseline: meta.owner_calibrate_baseline().or(ctx.calibrate_baseline),
            instant_changes: meta.owner_instant_changes() || ctx.instant_changes,
            instant_entrances: meta.owner_instant_entrances() || ctx.instant_entrances,
            trace_namespace: meta.owner_trace_namespace.as_deref().copied().or(ctx.trace_namespace),
            motion: meta.owner_motion.or(ctx.motion),
        };
        (Some(saved), b)
    } else {
        push_segment(path_buf, el.key.as_deref(), index);
        (None, ctx)
    };

    let flags = el.flags;
    let (flow, _) = crate::el::step_direction(base_ctx.flow, crate::el::DirEvent::of(el));
    let directed = flags.dir().is_some() || base_ctx.directed;
    let hidden = el.style.is_hidden() || base_ctx.hidden;
    let inert = hidden || flags.has(ElFlags::INERT) || base_ctx.inert;
    let (
        disabled_own,
        selection_enabled,
        freeze_own,
        secure_own,
        animated_changes,
        instant_entrances_own,
        trace_ns_own,
        motion_own,
        has_own_portals,
    ) = match el.cold.get() {
        Some(c) => (
            c.focus.disabled,
            c.selection_enabled,
            c.freeze_while_selected,
            c.a11y.secure || c.input.as_deref().is_some_and(|i| i.edit.is_secure()),
            c.animated_changes,
            c.instant_entrances,
            c.trace_namespace,
            c.motion,
            c.portal.as_deref().is_some_and(|p| !p.portals.is_empty()),
        ),
        None => (false, None, None, false, false, false, None, None, false),
    };
    let secure_own = secure_own || el.text.as_deref().is_some_and(|t| t.redacted);
    let disabled = disabled_own || base_ctx.disabled;
    let selection_off = crate::el::selection_off(selection_enabled, base_ctx.selection_off);
    let in_secure = secure_own || base_ctx.in_secure;
    let freeze_while_selected =
        !in_secure && crate::el::freeze_selected(freeze_own, base_ctx.freeze_while_selected);
    let group = if flags.has(ElFlags::SELECTION_GROUP) {
        Some(Rc::from(path_buf.as_str()))
    } else {
        base_ctx.group
    };
    let instant_changes =
        flags.has(ElFlags::INSTANT_CHANGES) || (base_ctx.instant_changes && !animated_changes);
    let instant_entrances = instant_entrances_own || base_ctx.instant_entrances;
    let trace_namespace = trace_ns_own.or(base_ctx.trace_namespace);
    let motion = motion_own.or(base_ctx.motion);
    let (lang, lang_set) = match el.cold.rare_get().and_then(|r| r.lang) {
        Some(explicit) => (explicit, true),
        None => (base_ctx.lang, base_ctx.lang_set),
    };
    let next_ctx = AuthorCtx {
        hidden,
        inert,
        disabled,
        selection_off,
        freeze_while_selected,
        in_secure,
        group,
        flow,
        directed,
        lang, lang_set, font_synthesis: el.cold.rare_get().and_then(|r| r.font_synthesis).or(base_ctx.font_synthesis), calibrate_baseline: el.cold.rare_get().and_then(|r| r.calibrate_baseline).or(base_ctx.calibrate_baseline),
        instant_changes,
        instant_entrances,
        trace_namespace,
        motion,
    };

    if has_own_portals
        && let Some(r) = el.cold.rare_get_mut_if_some()
        && let Some(p) = r.portal.as_deref_mut()
    {
        let drained = std::mem::take(&mut p.portals);
        p.owns_portal = true;
        let owner_path: Rc<str> = Rc::from(path_buf.as_str());
        let multi = drained.len() > 1;
        let mut unkeyed_ordinal = 0u32;
        let mut key_counts: Vec<(String, u32)> = if multi {
            Vec::with_capacity(drained.len())
        } else {
            Vec::new()
        };
        out.reserve(drained.len());
        for entry in drained {
            let slot = match entry.content.key.as_deref() {
                Some(_) if !multi => PortalSlot::Keyed { dup: 0 },
                Some(k) => {
                    let dup = if let Some((_, count)) =
                        key_counts.iter_mut().find(|(seen, _)| seen == k)
                    {
                        let d = *count;
                        *count = count.saturating_add(1);
                        d
                    } else {
                        key_counts.push((k.to_owned(), 1));
                        0
                    };
                    if dup > 0
                        && let Some(w) = warnings.as_deref_mut()
                    {
                        w.warn(
                            format!("dup-key:{owner_path}:{k}:{dup}"),
                            format!(
                                "rune: duplicate El::portal key {k:?} on owner {owner_path:?}; disambiguating as #p{dup}"
                            ),
                        );
                    }
                    PortalSlot::Keyed { dup }
                }
                None => {
                    let ordinal = unkeyed_ordinal;
                    unkeyed_ordinal = unkeyed_ordinal.saturating_add(1);
                    PortalSlot::Unkeyed { ordinal }
                }
            };
            out.push(ExtractedPortal {
                target: entry.target,
                content: entry.content,
                owner_path: Rc::clone(&owner_path),
                slot,
                ctx: next_ctx.clone(),
            });
        }
    }

    if el.memo_children().is_some_and(|m| m.has_portal) {
        el.expand_memo();
    }
    let shared_len = el.memo_children().map_or(0, |m| m.children.len());
    if el.children.is_empty() {
        if let Some(saved) = saved_path { *path_buf = saved; } else { path_buf.truncate(prev_len); }
    } else {
        stack.push(Step::Exit(prev_len, saved_path));
        stack.extend(el.children.iter_mut().enumerate().rev().map(|(j, child)| {
            Step::Enter(child, shared_len + j, next_ctx.clone())
        }));
    }
    }
}

fn collect_targets(
    root: &mut El,
    inherited_band: Option<EscapeBand>,
    cursor: &mut Vec<usize>,
    targets: &mut HashMap<String, TargetHost>,
    warnings: &mut Option<&mut PortalWarnings>,
) {
    enum Step<'a> { Enter(&'a mut El, Option<EscapeBand>, Option<usize>), Exit }
    let mut stack = vec![Step::Enter(root, inherited_band, None)];
    while let Some(step) = stack.pop() {
    let (el, inherited_band) = match step {
        Step::Enter(el, band, push_idx) => {
            if let Some(j) = push_idx { cursor.push(j); stack.push(Step::Exit); }
            (el, band)
        }
        Step::Exit => { cursor.pop(); continue; }
    };
    let band = el
        .cold
        .get()
        .and_then(|c| c.portal.as_deref())
        .and_then(|p| p.escape_band)
        .or(inherited_band);

    if let Some(name) = el
        .cold
        .get()
        .and_then(|c| c.portal.as_deref())
        .and_then(|p| p.overlay_target.as_ref())
        .map(OverlayTarget::name)
        && !name.is_empty()
    {
        let host = TargetHost {
            cursor: cursor.clone(),
            escape_band: band,
        };
        if targets.insert(name.to_owned(), host).is_some()
            && let Some(w) = warnings.as_deref_mut()
        {
            w.warn(
                ["dup:", name].concat(),
                format!(
                    "rune: duplicate OverlayTarget {name:?} mounted in the same window; last host in tree order wins"
                ),
            );
        }
    }

    if el.memo_children().is_some_and(|m| m.has_overlay_target) {
        el.expand_memo();
    }
    stack.extend(el.children.iter_mut().enumerate().rev().map(|(j, child)| {
        Step::Enter(child, band, Some(j))
    }));
    }
}

#[inline]
fn fallback_cursor(root: &El) -> &'static [usize] {
    if root.key.as_deref() == Some(crate::titlebar::FRAME_KEY) && !root.children.is_empty() {
        &[0]
    } else {
        &[]
    }
}

#[inline]
fn host_at_mut<'a>(mut cur: &'a mut El, cursor: &[usize]) -> &'a mut El {
    for &idx in cursor {
        cur = &mut cur.children[idx];
    }
    cur
}

fn ensure_out_of_flow(content: &mut El) {
    if !matches!(
        content.style.position(),
        Position::Absolute | Position::Fixed
    ) {
        content.style.set_position_absolute();
    }
}

#[allow(clippy::too_many_arguments)]
fn finalize_portal_content(
    meas: &mut Measurement<'_>,
    cx: &mut cx::CxCore,
    extracted: ExtractedPortal,
    fallback: bool,
    target_escape_band: Option<EscapeBand>,
    tx: &Tx,
    force_all: bool,
    bounds_xy: (f32, f32),
    keep_windows: bool,
) -> El {
    let ExtractedPortal {
        target,
        mut content,
        owner_path,
        slot,
        ctx,
    } = extracted;
    let duplicates = crate::input::key_diagnostics::repair(&mut content);
    meas.key_diagnostics.record_duplicates(duplicates);
    if fallback {
        ensure_out_of_flow(&mut content);
    }
    if ctx.hidden {
        content.style.set_hidden(true);
    }
    let mut meta_flags = 0u16;
    if fallback {
        meta_flags |= PortalFlags::FALLBACK;
    }
    if ctx.hidden {
        meta_flags |= PortalFlags::OWNER_HIDDEN;
    }
    if ctx.inert {
        meta_flags |= PortalFlags::OWNER_INERT;
    }
    if ctx.selection_off {
        meta_flags |= PortalFlags::OWNER_SELECTION_OFF;
    }
    if ctx.freeze_while_selected {
        meta_flags |= PortalFlags::OWNER_FREEZE_WHILE_SELECTED;
    }
    if ctx.in_secure {
        meta_flags |= PortalFlags::OWNER_IN_SECURE;
    }
    if ctx.directed {
        meta_flags |= PortalFlags::OWNER_DIRECTED;
    }
    if ctx.instant_changes {
        meta_flags |= PortalFlags::OWNER_INSTANT_CHANGES;
    }
    if ctx.instant_entrances {
        meta_flags |= PortalFlags::OWNER_INSTANT_ENTRANCES;
    }
    if ctx.lang_set { meta_flags |= PortalFlags::OWNER_LANG_SET; }
    if let Some(fs) = ctx.font_synthesis {
        meta_flags |= PortalFlags::OWNER_FONT_SYNTH_SET
            | if fs.weight { 0 } else { PortalFlags::OWNER_NO_SYNTH_WEIGHT }
            | if fs.style { 0 } else { PortalFlags::OWNER_NO_SYNTH_STYLE };
    }
    if let Some(cb) = ctx.calibrate_baseline { meta_flags |= PortalFlags::OWNER_CALIBRATE_BASELINE_SET | if cb { PortalFlags::OWNER_CALIBRATE_BASELINE } else { 0 }; }
    content.cold_mut().portal_mut().meta = Some(PortalMeta {
        target,
        owner_path: Rc::clone(&owner_path),
        slot,
        flags: PortalFlags::from_bits(meta_flags),
        owner_flow: ctx.flow,
        owner_lang: ctx.lang,
        owner_trace_namespace: ctx.trace_namespace.map(Box::new),
        owner_motion: ctx.motion,
        target_escape_band,
    });
    let mut prefix: Option<String> = None;
    if Measurement::may_have_retained_in(&content) {
        let p = prefix.get_or_insert_with(|| portal_prefix(&owner_path, slot));
        meas.expand_retained_subtree(&mut content, p, 0, cx, true);
    }
    if content.flags.has(ElFlags::HAS_VIRTUAL) {
        let p = prefix.get_or_insert_with(|| portal_prefix(&owner_path, slot));
        meas.window_tree(
            &mut content,
            p,
            0,
            None,
            tx,
            force_all,
            bounds_xy,
            ctx.inert,
            ctx.disabled,
            ctx.selection_off,
            ctx.freeze_while_selected,
            ctx.in_secure,
            ctx.group.as_deref(),
            false,
            keep_windows,
            false,
        );
        if Measurement::may_have_retained_in(&content) {
            meas.expand_retained_subtree(&mut content, p, 0, cx, false);
        }
    }
    content
}

/// Relocates every inline [`El::portal`] subtree in `root` into its matching same-window
/// [`El::overlay_target`] container (or falls back safely to the window root layer with a
/// deduplicated diagnostic when no non-cyclic target matches).
///
/// `marks` holds `(portal_gen, overlay_target_gen)` captured immediately before the view ran so
/// commits that neither attached a portal nor hit a portal-bearing memo return in `O(1)`.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn relocate_portals(
    meas: &mut Measurement<'_>,
    root: &mut El,
    cx: &mut cx::CxCore,
    tx: &Tx,
    force_all: bool,
    bounds_xy: (f32, f32),
    keep_windows: bool,
    marks: (u64, u64),
) {
    if let Some(w) = meas.portal_warnings.as_deref_mut() {
        w.begin_commit();
    }
    let (portal_start, target_start) = marks;
    if portal_gen() == portal_start && !root.flags.has(ElFlags::HAS_PORTAL) {
        return;
    }
    #[cfg(any(test, feature = "test-helpers"))]
    if let Some(w) = meas.portal_warnings.as_deref_mut() {
        w.scans = w.scans.saturating_add(1);
    }
    let mut scratch = take_portal_scratch();
    let PortalScratch { extracted, targets, cursor, path_buf } = &mut *scratch;
    if path_buf.capacity() < 128 {
        path_buf.reserve(128);
    }
    let mut any_target_seen = overlay_target_gen() != target_start || portal_gen() == portal_start;
    let mut any_nested_portal = true;

    for _round in 0..MAX_PORTAL_DEPTH {
        extracted.clear();
        path_buf.clear();
        let default_ctx = AuthorCtx::default();
        collect_portals(
            root,
            path_buf,
            0,
            &default_ctx,
            &mut meas.portal_warnings,
            extracted,
        );
        if extracted.is_empty() {
            return;
        }
        targets.clear();
        cursor.clear();
        if any_target_seen {
            collect_targets(
                root,
                None,
                cursor,
                targets,
                &mut meas.portal_warnings,
            );
        }
        any_nested_portal = false;
        let fb = fallback_cursor(root);
        for item in extracted.drain(..) {
            let name = item.target.name();
            let resolved = (!name.is_empty()).then(|| targets.get(name)).flatten();
            let (dest, fallback, band) = match resolved {
                Some(host) => (host.cursor.as_slice(), false, host.escape_band),
                None => {
                    if let Some(w) = meas.portal_warnings.as_deref_mut() {
                        if name.is_empty() {
                            w.warn(
                                ["empty:", &*item.owner_path].concat(),
                                format!(
                                    "rune: El::portal at {:?} has an empty OverlayTarget name; falling back to root layer",
                                    item.owner_path
                                ),
                            );
                        } else {
                            w.warn(
                                ["missing:", &*item.owner_path, ":", name].concat(),
                                format!(
                                    "rune: El::portal at {:?} could not find OverlayTarget {name:?} in this window; falling back to root layer",
                                    item.owner_path
                                ),
                            );
                        }
                    }
                    (fb, true, None)
                }
            };
            let content = finalize_portal_content(
                meas,
                cx,
                item,
                fallback,
                band,
                tx,
                force_all,
                bounds_xy,
                keep_windows,
            );
            let (child_portal, child_target) = scan_portal_flags(&content);
            any_nested_portal |= child_portal;
            any_target_seen |= child_target;
            host_at_mut(root, dest).push_child(content);
        }
        if !any_nested_portal {
            return;
        }
    }

    // Depth cap hit (pathological deep portal chain): drain remaining portals in FIFO declaration
    // order into the window root fallback layer so no portal content is dropped or loops forever.
    if any_nested_portal {
        if let Some(w) = meas.portal_warnings.as_deref_mut() {
            w.warn(
                "depth".to_owned(),
                format!(
                    "rune: El::portal nesting exceeded max depth ({MAX_PORTAL_DEPTH}); placing remaining portals in root fallback layer"
                ),
            );
        }
        let mut initial = Vec::new();
        path_buf.clear();
        let default_ctx = AuthorCtx::default();
        collect_portals(
            root,
            path_buf,
            0,
            &default_ctx,
            &mut meas.portal_warnings,
            &mut initial,
        );
        let mut queue: VecDeque<ExtractedPortal> = initial.into();
        let mut nested = Vec::new();
        let fb = fallback_cursor(root);
        while let Some(mut item) = queue.pop_front() {
            if scan_portal_flags(&item.content).0 {
                nested.clear();
                *path_buf = portal_prefix(&item.owner_path, item.slot);
                collect_portals(
                    &mut item.content,
                    path_buf,
                    0,
                    &item.ctx,
                    &mut meas.portal_warnings,
                    &mut nested,
                );
                queue.extend(nested.drain(..));
            }
            let content = finalize_portal_content(
                meas,
                cx,
                item,
                true,
                None,
                tx,
                force_all,
                bounds_xy,
                keep_windows,
            );
            host_at_mut(root, fb).push_child(content);
        }
    }
}

#[derive(Default)]
struct PortalScratch {
    extracted: Vec<ExtractedPortal>,
    targets: HashMap<String, TargetHost>,
    cursor: Vec<usize>,
    path_buf: String,
}

impl ScratchBuf for PortalScratch {
    #[inline]
    fn clear(&mut self) {
        self.extracted.clear();
        self.targets.clear();
        self.cursor.clear();
        self.path_buf.clear();
    }
    fn cap(&mut self) {
        shrink_clear(&mut self.extracted, 32);
        clear_shrink_map(&mut self.targets, 32);
        shrink_clear(&mut self.cursor, 32);
        clear_shrink_string(&mut self.path_buf, 512);
    }
    fn trim(&mut self) {
        shrink_clear(&mut self.extracted, 8);
        clear_shrink_map(&mut self.targets, 8);
        shrink_clear(&mut self.cursor, 16);
        clear_shrink_string(&mut self.path_buf, 128);
    }
    #[inline]
    fn retained_bytes(&self) -> usize {
        vec_cap_bytes(&self.extracted)
            .saturating_add(map_cap_bytes(&self.targets))
            .saturating_add(vec_cap_bytes(&self.cursor))
            .saturating_add(self.path_buf.capacity())
    }
}

rune_core::tls::thread_local! {
    static PORTAL_SCRATCH: RefCell<ScratchSlot<PortalScratch>> =
        const { RefCell::new(ScratchSlot::new()) };
}

fn rest_portal_scratch() { rest_slot(&PORTAL_SCRATCH); }
fn trim_portal_scratch() { trim_slot(&PORTAL_SCRATCH); }

#[inline]
fn take_portal_scratch() -> ScratchGuard<PortalScratch> {
    take_slot(&PORTAL_SCRATCH, rest_portal_scratch, trim_portal_scratch)
}

/// Effective explicit [`EscapeBand`] on node `i`: its own [`El::escape_band`](crate::El::escape_band),
/// else the nearest ancestor's explicit band, a portal root's inherited `OverlayTarget` band, or
/// (when the target host is unbanded) the logical owner's enclosing band.
#[doc(hidden)] pub fn effective_escape_band(
    tree: &types::TreeState,
    mut i: usize,
) -> Option<EscapeBand> {
    let mut limit = tree.slot_cap();
    while limit > 0 {
        limit -= 1;
        let n = tree.get_node(i)?;
        if let Some(p) = n.cold.get().and_then(|c| c.portal.as_deref()) {
            if let Some(band) = p.escape_band {
                return Some(band);
            }
            if let Some(meta) = p.meta.as_ref() {
                if let Some(band) = meta.target_escape_band {
                    return Some(band);
                }
                if let Some(owner_idx) = tree.index_of_path(&meta.owner_path)
                    && owner_idx != i
                {
                    i = owner_idx;
                    continue;
                }
            }
        }
        let Some(parent) = n.parent() else { break };
        i = parent;
    }
    None
}

/// Live node index of portal root `i`'s logical owner, if `i` is a relocated portal root and its
/// owner is still mounted in `tree`.
#[inline]
#[doc(hidden)] pub fn portal_owner_index(tree: &types::TreeState, i: usize) -> Option<usize> {
    let owner = tree.get_node(i)?.portal_owner_path()?;
    tree.index_of_path(owner).filter(|&oi| oi != i)
}

impl RuntimeCore {
    /// Live node index of the nearest enclosing [`El::portal`](crate::El::portal) root's logical
    /// owner for node `i` (including `i` itself), if mounted outside `i`'s subtree.
    #[doc(hidden)] pub fn enclosing_portal_owner_index(&self, i: usize) -> Option<usize> {
        let mut cur = Some(i);
        let mut limit = self.tree.slot_cap();
        while let Some(a) = cur
            && limit > 0
        {
            limit -= 1;
            if let Some(oi) = portal_owner_index(&self.tree, a)
                && !self.tree.is_descendant(oi, i)
            {
                return Some(oi);
            }
            cur = self.tree.node(a).parent();
        }
        None
    }

    /// Bounded diagnostics recorded on the last commit for missing, empty, duplicate, or cyclic
    /// [`OverlayTarget`] declarations.
    #[inline]
    #[doc(hidden)] pub fn portal_warnings(&self) -> &[String] {
        self.commit.portal_warnings()
    }
}
