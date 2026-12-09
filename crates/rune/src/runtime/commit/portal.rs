//! Same-window inline portal relocation, diagnostics, and split-tree owner/escape-band helpers.
//!
//! Runs inside [`Measurement::build_tree`] after virtual list windowing and before flattening:
//! extracts [`El::portal`](crate::El::portal) attachments from their logical owners in DFS
//! pre-order, resolves each against the live [`El::overlay_target`](crate::El::overlay_target)
//! hosts in the same window (excluding targets nested inside the extracted portal itself so
//! self-cycles are impossible), and attaches each portal root once into its target (or the
//! window's root layer with a deduplicated diagnostic warning when no matching target exists).

use std::rc::Rc;

use rune_motion::Spring;

use super::*;
use super::path::{node_path, portal_prefix, push_portal_root};
use crate::el::{ElFlags, EscapeBand, Flow, OverlayTarget, PortalMeta};

/// Maximum retained portal warning strings / deduplication keys per window.
pub(in crate::runtime) const MAX_PORTAL_WARNINGS: usize = 64;

/// Maximum nested portal relocation rounds per commit before falling back safely to root.
const MAX_PORTAL_DEPTH: usize = 16;

/// Bounded per-window diagnostic state for missing, empty, duplicate, or cyclic [`OverlayTarget`]s.
#[derive(Default)]
pub(in crate::runtime) struct PortalWarnings {
    /// Warnings produced during the most recent committing pass.
    current: Vec<String>,
    /// Bounded deduplication set of already-printed warning keys so repeated frames do not spam stderr.
    printed: HashSet<String>,
}

impl PortalWarnings {
    #[inline]
    pub(in crate::runtime) fn begin_commit(&mut self) {
        self.current.clear();
    }

    pub(in crate::runtime) fn warn(&mut self, key: String, message: String) {
        if self.current.len() < MAX_PORTAL_WARNINGS
            && !self.current.iter().any(|existing| existing == &message)
        {
            self.current.push(message.clone());
        }
        if self.printed.len() < MAX_PORTAL_WARNINGS && self.printed.insert(key) {
            eprintln!("{message}");
        }
    }

    #[inline]
    pub(in crate::runtime) fn warnings(&self) -> &[String] {
        &self.current
    }

    pub(in crate::runtime) fn rest(&mut self) {
        crate::runtime::rest::shrink_vec(&mut self.current, 8);
        crate::runtime::rest::shrink_set(&mut self.printed, 16);
    }
}

#[derive(Clone, Copy)]
struct AuthorCtx {
    inert: bool,
    selection_off: bool,
    flow: Flow,
    directed: bool,
    instant_changes: bool,
    instant_entrances: bool,
    trace_namespace: Option<(&'static str, &'static str)>,
    motion: Option<Spring>,
}

impl Default for AuthorCtx {
    fn default() -> Self {
        Self {
            inert: false,
            selection_off: false,
            flow: Flow::Ltr,
            directed: false,
            instant_changes: false,
            instant_entrances: false,
            trace_namespace: None,
            motion: None,
        }
    }
}

struct ExtractedPortal {
    target: OverlayTarget,
    content: El,
    owner_path: Rc<str>,
    ordinal: u32,
    ctx: AuthorCtx,
}

struct TargetHost {
    cursor: Vec<usize>,
    escape_band: Option<EscapeBand>,
}

/// Fast-path scan checking whether `el` or any descendant (skipping memos without portals in O(1))
/// holds an unextracted [`El::portal`] attachment.
fn contains_portal(el: &El) -> bool {
    el.cold.get().is_some_and(|c| c.portal.as_deref().is_some_and(|p| !p.portals.is_empty()))
        || el.memo_children().is_some_and(|m| m.has_portal)
        || el.children.iter().any(contains_portal)
}

fn collect_portals(
    el: &mut El,
    parent_path: &str,
    index: usize,
    ctx: AuthorCtx,
    out: &mut Vec<ExtractedPortal>,
) {
    let (path, base_ctx) = if let Some(meta) = el
        .cold
        .get()
        .and_then(|c| c.portal.as_deref())
        .and_then(|p| p.meta.as_ref())
    {
        let mut p = String::new();
        push_portal_root(&mut p, &meta.owner_path, meta.ordinal, el.key.as_deref());
        let b = AuthorCtx {
            inert: meta.owner_inert || ctx.inert,
            selection_off: meta.owner_selection_off || ctx.selection_off,
            flow: if meta.owner_directed { meta.owner_flow } else { ctx.flow },
            directed: meta.owner_directed || ctx.directed,
            instant_changes: meta.owner_instant_changes || ctx.instant_changes,
            instant_entrances: meta.owner_instant_entrances || ctx.instant_entrances,
            trace_namespace: meta.owner_trace_namespace.or(ctx.trace_namespace),
            motion: meta.owner_motion.or(ctx.motion),
        };
        (p, b)
    } else {
        (node_path(parent_path, el.key.as_deref(), index), ctx)
    };

    let flags = el.flags;
    let (flow, _) = crate::el::step_direction(base_ctx.flow, crate::el::DirEvent::of(el));
    let directed = flags.dir().is_some() || base_ctx.directed;
    let inert = flags.has(ElFlags::INERT) || base_ctx.inert;
    let (selection_enabled, animated_changes, instant_entrances_own, trace_ns_own, motion_own) =
        match el.cold.get() {
            Some(c) => (
                c.selection_enabled,
                c.animated_changes,
                c.instant_entrances,
                c.trace_namespace,
                c.motion,
            ),
            None => (None, false, false, None, None),
        };
    let selection_off = crate::el::selection_off(selection_enabled, base_ctx.selection_off);
    let instant_changes =
        flags.has(ElFlags::INSTANT_CHANGES) || (base_ctx.instant_changes && !animated_changes);
    let instant_entrances = instant_entrances_own || base_ctx.instant_entrances;
    let trace_namespace = trace_ns_own.or(base_ctx.trace_namespace);
    let motion = motion_own.or(base_ctx.motion);
    let next_ctx = AuthorCtx {
        inert,
        selection_off,
        flow,
        directed,
        instant_changes,
        instant_entrances,
        trace_namespace,
        motion,
    };

    if el.cold.get().is_some_and(|c| c.portal.as_deref().is_some_and(|p| !p.portals.is_empty()))
        && let Some(c) = el.cold.get_mut_if_some()
        && let Some(p) = c.portal.as_deref_mut()
    {
        let drained = std::mem::take(&mut p.portals);
        p.owns_portal = true;
        let owner_path: Rc<str> = Rc::from(path.as_str());
        for (ordinal, entry) in drained.into_iter().enumerate() {
            out.push(ExtractedPortal {
                target: entry.target,
                content: entry.content,
                owner_path: Rc::clone(&owner_path),
                ordinal: ordinal as u32,
                ctx: next_ctx,
            });
        }
    }

    if el.memo_children().is_some_and(|m| m.has_portal) {
        el.expand_memo();
    }
    let shared_len = el.memo_children().map_or(0, |m| m.children.len());
    for (j, child) in el.children.iter_mut().enumerate() {
        if contains_portal(child) {
            collect_portals(child, &path, shared_len + j, next_ctx, out);
        }
    }
}

fn contains_overlay_target(el: &El) -> bool {
    el.cold.get().is_some_and(|c| c.portal.as_deref().is_some_and(|p| p.overlay_target.is_some()))
        || el.memo_children().is_some_and(|m| m.has_overlay_target)
        || el.children.iter().any(contains_overlay_target)
}

fn collect_targets(
    el: &mut El,
    inherited_band: Option<EscapeBand>,
    cursor: &mut Vec<usize>,
    targets: &mut HashMap<String, TargetHost>,
    warnings: &mut Option<&mut PortalWarnings>,
) {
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
        let host = TargetHost { cursor: cursor.clone(), escape_band: band };
        if targets.insert(name.to_owned(), host).is_some()
            && let Some(w) = warnings.as_deref_mut()
        {
            w.warn(
                format!("dup:{name}"),
                format!(
                    "rune: duplicate OverlayTarget {name:?} mounted in the same window; last host in tree order wins"
                ),
            );
        }
    }

    if el.memo_children().is_some_and(|m| m.has_overlay_target) {
        el.expand_memo();
    }
    for (j, child) in el.children.iter_mut().enumerate() {
        if contains_overlay_target(child) {
            cursor.push(j);
            collect_targets(child, band, cursor, targets, warnings);
            cursor.pop();
        }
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
    if !matches!(content.style.position(), Position::Absolute | Position::Fixed) {
        content.style.set_position_absolute();
    }
}

#[allow(clippy::too_many_arguments)]
fn finalize_portal_content(
    meas: &mut Measurement<'_>,
    extracted: ExtractedPortal,
    fallback: bool,
    target_escape_band: Option<EscapeBand>,
    tx: &Tx,
    force_all: bool,
    bounds_xy: (f32, f32),
    keep_windows: bool,
) -> El {
    let ExtractedPortal { target, mut content, owner_path, ordinal, ctx } = extracted;
    let duplicates = crate::input::key_diagnostics::repair(&mut content);
    if !duplicates.is_empty() {
        match meas.key_warnings.as_mut() {
            Some(warnings) => warnings.extend(duplicates.into_iter().map(|d| d.message)),
            None => crate::input::key_diagnostics::warn_once(&duplicates),
        }
    }
    if fallback {
        ensure_out_of_flow(&mut content);
    }
    content.cold_mut().portal_mut().meta = Some(PortalMeta {
        target,
        owner_path: Rc::clone(&owner_path),
        ordinal,
        fallback,
        owner_inert: ctx.inert,
        owner_selection_off: ctx.selection_off,
        owner_flow: ctx.flow,
        owner_directed: ctx.directed,
        owner_instant_changes: ctx.instant_changes,
        owner_instant_entrances: ctx.instant_entrances,
        owner_trace_namespace: ctx.trace_namespace,
        owner_motion: ctx.motion,
        target_escape_band,
    });
    if content.flags.has(ElFlags::HAS_VIRTUAL) {
        let prefix = portal_prefix(&owner_path, ordinal);
        meas.window_tree(
            &mut content,
            &prefix,
            0,
            None,
            tx,
            force_all,
            bounds_xy,
            ctx.inert,
            false,
            ctx.selection_off,
            None,
            false,
            keep_windows,
            false,
        );
    }
    content
}

/// Relocates every inline [`El::portal`] subtree in `root` into its matching same-window
/// [`El::overlay_target`] container (or falls back safely to the window root layer with a
/// deduplicated diagnostic when no non-cyclic target matches).
pub(super) fn relocate_portals(
    meas: &mut Measurement<'_>,
    root: &mut El,
    tx: &Tx,
    force_all: bool,
    bounds_xy: (f32, f32),
    keep_windows: bool,
) {
    if let Some(w) = meas.portal_warnings.as_deref_mut() {
        w.begin_commit();
    }
    if !crate::el::portal::any_portal_created() || !contains_portal(root) {
        return;
    }
    let mut extracted = Vec::new();
    let mut targets: HashMap<String, TargetHost> = HashMap::default();
    let mut cursor = Vec::new();
    for _round in 0..MAX_PORTAL_DEPTH {
        extracted.clear();
        collect_portals(root, "", 0, AuthorCtx::default(), &mut extracted);
        if extracted.is_empty() {
            return;
        }
        targets.clear();
        cursor.clear();
        if contains_overlay_target(root) {
            collect_targets(root, None, &mut cursor, &mut targets, &mut meas.portal_warnings);
        }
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
                                format!("empty:{}", item.owner_path),
                                format!(
                                    "rune: El::portal at {:?} has an empty OverlayTarget name; falling back to root layer",
                                    item.owner_path
                                ),
                            );
                        } else {
                            w.warn(
                                format!("missing:{}:{name}", item.owner_path),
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
                item,
                fallback,
                band,
                tx,
                force_all,
                bounds_xy,
                keep_windows,
            );
            host_at_mut(root, dest).push_child(content);
        }
    }
    // Depth cap hit (pathological deep/self-generating portal chain): drain anything remaining into
    // the window root fallback layer so no portal content is silently dropped or loops forever.
    if contains_portal(root) {
        if let Some(w) = meas.portal_warnings.as_deref_mut() {
            w.warn(
                "depth".to_owned(),
                format!(
                    "rune: El::portal nesting exceeded max depth ({MAX_PORTAL_DEPTH}); placing remaining portals in root fallback layer"
                ),
            );
        }
        let mut stack = Vec::new();
        collect_portals(root, "", 0, AuthorCtx::default(), &mut stack);
        let fb = fallback_cursor(root);
        while let Some(mut item) = stack.pop() {
            if contains_portal(&item.content) {
                let prefix = portal_prefix(&item.owner_path, item.ordinal);
                collect_portals(&mut item.content, &prefix, 0, item.ctx, &mut stack);
            }
            let content = finalize_portal_content(
                meas,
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

/// Effective explicit [`EscapeBand`] on node `i`: its own [`El::escape_band`](crate::El::escape_band),
/// else the nearest ancestor's explicit band or a portal root's inherited `OverlayTarget` band.
#[inline]
pub(in crate::runtime) fn effective_escape_band(nodes: &[Node], mut i: usize) -> Option<EscapeBand> {
    let mut limit = nodes.len();
    while limit > 0 {
        limit -= 1;
        let n = &nodes[i];
        if let Some(p) = n.cold.get().and_then(|c| c.portal.as_deref()) {
            if let Some(band) = p.escape_band {
                return Some(band);
            }
            if let Some(band) = p.meta.as_ref().and_then(|m| m.target_escape_band) {
                return Some(band);
            }
        }
        let Some(parent) = n.parent else { break };
        i = parent;
    }
    None
}

/// Live node index of portal root `i`'s logical owner, if `i` is a relocated portal root and its
/// owner is still mounted in `tree`.
#[inline]
pub(crate) fn portal_owner_index(tree: &types::TreeState, i: usize) -> Option<usize> {
    let owner = tree.nodes.get(i)?.portal_owner_path()?;
    tree.index_of_path(owner).filter(|&oi| oi != i)
}

impl RuntimeCore {
    /// Live node index of the nearest enclosing [`El::portal`](crate::El::portal) root's logical
    /// owner for node `i` (including `i` itself), if mounted outside `i`'s subtree.
    pub(crate) fn enclosing_portal_owner_index(&self, i: usize) -> Option<usize> {
        let mut cur = Some(i);
        let mut limit = self.tree.nodes.len();
        while let Some(a) = cur && limit > 0 {
            limit -= 1;
            if let Some(oi) = portal_owner_index(&self.tree, a)
                && !self.tree.is_descendant(oi, i)
            {
                return Some(oi);
            }
            cur = self.tree.nodes[a].parent;
        }
        None
    }

    /// Bounded diagnostics recorded on the last commit for missing, empty, duplicate, or cyclic
    /// [`OverlayTarget`] declarations.
    #[inline]
    pub(crate) fn portal_warnings(&self) -> &[String] {
        self.commit.portal_warnings()
    }
}

#[cfg(test)]
#[path = "portal_tests.rs"]
mod tests;