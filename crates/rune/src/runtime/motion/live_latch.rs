//! Live values bound to elements: subscribing to their sources, the wake lane, and latching
//! what they publish into the scene each frame.
use super::*;
use std::sync::atomic::Ordering;

/// Whether a window has live work, as one state: hidden or visible, whether a value waits for the
/// next frame, and whether a frame is reading the sources.
///
/// The shared [`crate::live::Wake`] is the other thread's half: publication and visibility
/// changes share an atomic so only one writer wakes the host. [`LiveLane`] owns that wake
/// beside this state, and reads it only when a step asks
/// (at the frame boundary), so the state never has to be written by another thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LiveWake {
    /// Hidden: no frame latches or draws. `dirty` is work kept for the frame after showing.
    Hidden { dirty: bool },
    /// Visible, and nothing waits.
    Idle,
    /// Visible, with a value waiting for the next frame.
    Pending,
    /// A frame has taken the shared wake and is reading what it published. `dirty` is work that
    /// landed after the take, or a value still moving, kept for the next frame.
    Latching { dirty: bool },
}

/// Something that changes whether a window has live work to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LiveEvent {
    /// The window showed or hid (`Runtime::set_live_visible`).
    Show,
    Hide,
    /// A commit re-derived the bound sources; `sampled` says the scene binds a value to read.
    Subscribe { sampled: bool },
    /// A prune re-derived them; `keep` is whether a value was waiting before it.
    Prune { keep: bool },
    /// A live-only event published without a commit.
    Set,
    /// The frame is reading the sources now, after `LiveLane::latch_begin` found work.
    LatchBegin,
    /// The latch read the sources; `active` says one is still moving.
    LatchEnd { active: bool },
    /// A visible frame had no bound sources to read, so any pending wake is cleared.
    Clear,
}

impl LiveWake {
    /// Work kept for a later frame.
    fn dirty(self) -> bool {
        match self {
            LiveWake::Hidden { dirty } | LiveWake::Latching { dirty } => dirty,
            LiveWake::Pending => true,
            LiveWake::Idle => false,
        }
    }

    /// One transition. Only a frame with work to do reaches this; the empty and hidden fast
    /// paths return first. Returns the next state and the event's answer: whether the latch
    /// should read, or whether a read value is still moving.
    pub(crate) fn step(self, event: LiveEvent) -> (LiveWake, bool) {
        use LiveWake::{Hidden, Idle, Latching, Pending};
        match (self, event) {
            // A hidden window keeps a value for its first visible frame.
            (Hidden { dirty }, LiveEvent::Show) => (if dirty { Pending } else { Idle }, dirty),
            (_, LiveEvent::Show) => (self, self.dirty()),
            (s, LiveEvent::Hide) => (Hidden { dirty: s.dirty() }, false),
            // A commit resets the waiting bit to whether the scene bound a value.
            (Hidden { .. }, LiveEvent::Subscribe { sampled }) => (Hidden { dirty: sampled }, sampled),
            (_, LiveEvent::Subscribe { sampled }) => (if sampled { Pending } else { Idle }, sampled),
            // A prune keeps only work the state already had.
            (s, LiveEvent::Prune { keep }) => {
                let dirty = s.dirty() && keep;
                let next = match s {
                    Hidden { .. } => Hidden { dirty },
                    _ if dirty => Pending,
                    _ => Idle,
                };
                (next, dirty)
            }
            // A live-only event published a value without a commit: one is owed next frame.
            (Hidden { .. }, LiveEvent::Set) => (Hidden { dirty: true }, true),
            (_, LiveEvent::Set) => (Pending, true),
            // The frame reads what it took; a hidden window or one with no sources never gets here.
            (_, LiveEvent::LatchBegin) => (Latching { dirty: false }, true),
            // A value still moving after the read keeps the next frame due.
            (Hidden { dirty }, LiveEvent::LatchEnd { active }) => (Hidden { dirty: dirty || active }, active),
            (_, LiveEvent::LatchEnd { active }) => (if active { Pending } else { Idle }, active),
            // A visible frame with no bound sources has nothing to read, so any pending wake is spent.
            (Hidden { .. }, LiveEvent::Clear) => (self, false),
            (_, LiveEvent::Clear) => (Idle, false),
        }
    }
}

/// A window's live wake: the state above and the shared [`crate::live::Wake`] publishers notify.
pub(crate) struct LiveLane {
    wake: Arc<crate::live::Wake>,
    state: LiveWake,
}

impl LiveLane {
    pub(crate) fn new(waker: Waker) -> Self {
        Self { wake: crate::live::Wake::new(waker), state: LiveWake::Idle }
    }

    /// The shared wake, for a source to subscribe to and a video to notify.
    pub(crate) fn waker(&self) -> &Arc<crate::live::Wake> { &self.wake }

    /// Install a new wake lane, keeping the visibility and the work the last one held.
    pub(crate) fn replace_waker(&mut self, waker: Waker) {
        self.wake = crate::live::Wake::new(waker);
        self.wake.visible(self.visible());
    }

    pub(crate) fn visible(&self) -> bool { !matches!(self.state, LiveWake::Hidden { .. }) }

    pub(crate) fn dirty(&self) -> bool { self.state.dirty() }

    /// Whether a value waits for this window. Hidden windows keep their wake for show, and a
    /// step's own dirty bit is checked before the shared atomic, as published values always were.
    pub(crate) fn pending(&self) -> bool {
        match self.state {
            LiveWake::Hidden { .. } => false,
            LiveWake::Pending => true,
            LiveWake::Idle => self.wake.visible_pending(),
            LiveWake::Latching { dirty } => dirty || self.wake.visible_pending(),
        }
    }

    pub(crate) fn set_visible(&mut self, visible: bool) {
        self.wake.visible(visible);
        self.apply(if visible { LiveEvent::Show } else { LiveEvent::Hide });
    }

    /// A source published on another thread.
    #[cfg(test)]
    pub(crate) fn publish(&self) { self.wake.notify(); }

    pub(crate) fn subscribed(&mut self, sampled: bool) { self.apply(LiveEvent::Subscribe { sampled }); }

    pub(crate) fn pruned(&mut self, keep: bool) { self.apply(LiveEvent::Prune { keep }); }

    /// A live-only event published a value without a commit.
    pub(crate) fn set(&mut self) { self.apply(LiveEvent::Set); }

    /// Take the shared wake for this frame; a hidden window keeps it for show. The take never
    /// changes what the UI thread holds, so a visible frame with nothing pending does no work
    /// beyond dev's visibility test and swap.
    pub(crate) fn take(&mut self) -> bool {
        if !self.visible() { return false; }
        self.wake.take_visible()
    }

    /// Whether the frame should read its sources now. A hidden or clean frame returns before
    /// any transition. A visible frame with no bound sources has nothing to read, so any
    /// pending wake is cleared rather than keeping the window redrawing until the next commit.
    pub(crate) fn latch_begin(&mut self, can: bool, has_subs: bool) -> bool {
        if !self.visible() { return false; }
        if !has_subs {
            if self.state.dirty() { self.apply(LiveEvent::Clear); }
            return false;
        }
        if !can && !self.state.dirty() { return false; }
        self.apply1(LiveEvent::LatchBegin)
    }

    /// Whether a read value is still moving.
    pub(crate) fn latch_end(&mut self, active: bool) -> bool {
        self.apply1(LiveEvent::LatchEnd { active })
    }

    fn apply(&mut self, event: LiveEvent) { let (state, _) = self.state.step(event); self.state = state; }

    fn apply1(&mut self, event: LiveEvent) -> bool {
        let (state, answer) = self.state.step(event);
        self.state = state;
        answer
    }
}

#[cfg(test)]
thread_local! {
    static SOURCE_KEY_COMPARISONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Key for `FrameState::live_subscriptions`. Compiles to a plain `u64` outside tests; in tests,
/// equality comparisons count lookups so regression tests prove `subscribe_live` is linear.
#[derive(Clone, Copy, Debug, Eq)]
#[repr(transparent)]
pub(super) struct SourceKey(pub(super) u64);

impl std::hash::Hash for SourceKey {
    #[inline]
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) { self.0.hash(state); }
}

#[cfg(not(test))]
impl PartialEq for SourceKey {
    #[inline]
    fn eq(&self, other: &Self) -> bool { self.0 == other.0 }
}

#[cfg(test)]
impl PartialEq for SourceKey {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        SOURCE_KEY_COMPARISONS.with(|c| c.set(c.get() + 1));
        self.0 == other.0
    }
}

#[cfg(test)]
fn take_source_key_comparisons() -> usize {
    SOURCE_KEY_COMPARISONS.with(|c| c.replace(0))
}

impl timer_wake::FrameState {
    pub(in crate::runtime) fn subscribe_live(
        &mut self,
        nodes: &mut [Node],
        live: &[usize],
        has_live_pixels: bool,
        scene: &Scene,
        clock: f64,
    ) {
        for &i in live {
            if let Some(node) = nodes.get_mut(i)
                && let Some(rare) = node.cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some())
            {
                for bound in &mut rare.live { bound.attach(&self.live_clock, clock); }
            }
        }
        if live.is_empty() && !has_live_pixels && self.live_subscriptions.is_empty() {
            self.live.subscribed(false);
            return;
        }
        for sub in self.live_subscriptions.values() { sub.active.store(false, Ordering::Release); }
        // Pixels only wake: each frame's build uploads their current image, so unlike bound
        // values they leave nothing to sample on a later visible frame.
        let mut sampled = false;
        let mut visit = |node: &Node| {
            let tc = node.text().and_then(|t| t.cold.get());
            let text = tc.and_then(|c| c.live.as_ref()).map(|t| &t.source);
            let vc = node.vis.cold.get();
            let pixels = vc.and_then(|v| v.pixels.as_ref()).map(|p| &p.source);
            let shape_live = vc.and_then(|v| v.shape_builder.as_ref()).and_then(|sb| sb.live_source());
            let has_shader_live = vc.and_then(|v| v.shader.as_ref()).is_some_and(|s| s.has_live());
            let has_live = node.cold.get().is_some_and(|c| !c.live.is_empty());
            let has_pill_pixels = tc.is_some_and(|c| c.pills.iter().any(crate::text::PillChip::has_image));
            if !has_live && !has_shader_live && text.is_none() && pixels.is_none() && shape_live.is_none() && !has_pill_pixels {
                return;
            }
            // An element removed outright leaves the scene now but `nodes` only at the next
            // prune. Exiting elements and their children are still drawn, so their text and
            // pixels keep waking until the exit ends (commit already dropped their bindings).
            if !scene.contains(node.id) { return; }
            sampled |= text.is_some() || has_live;
            let pill_pixels = tc
                .into_iter()
                .flat_map(|c| c.pills.iter())
                .filter_map(|p| p.image.as_ref().or_else(|| p.bare.as_deref().and_then(|b| b.image.as_ref())).map(|px| &px.source));
            let shader_live = vc
                .and_then(|v| v.shader.as_ref())
                .into_iter()
                .flat_map(|s| s.live_sources());
            for source in node.live.iter().map(|b| &b.source).chain(text).chain(pixels).chain(shape_live).chain(pill_pixels).chain(shader_live) {
                self.live_subscriptions
                    .entry(SourceKey(source.id()))
                    .and_modify(|sub| sub.active.store(true, Ordering::Release))
                    .or_insert_with(|| source.subscribe(self.live.waker()));
            }
        };
        if has_live_pixels {
            for node in nodes.iter() { visit(node); }
        } else {
            for &i in live {
                if let Some(node) = nodes.get(i) { visit(node); }
            }
        }
        self.live_subscriptions.retain(|_, s| s.active.load(Ordering::Acquire));
        self.live.subscribed(sampled);
    }

    /// Latches live text and bindings on nodes `live` (`NodeLists::live`) of `nodes`.
    /// Only `nodes[..present_len]` are mounted in `taffy`; retired exiting nodes at
    /// `i >= present_len` keep updating their text in place without touching `taffy`.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::runtime) fn latch_live(
        &mut self,
        nodes: &mut [Node],
        tables: &mut types::NodeTables,
        present_len: usize,
        live: &[usize],
        frozen_texts: &crate::runtime::selectable::freeze::FrozenMap,
        scene: &mut Scene,
        text: &mut TextSystem,
        taffy: &mut LayoutEngine,
        scale: f32,
        clock: f64,
        pending: bool,
    ) -> bool {
        self.last_latch_mutated = false;
        if !self.live.latch_begin(pending, !self.live_subscriptions.is_empty()) { return false; }
        let mut active = false;
        let mut mutated = false;
        let mut text_changed = false;
        let mut inline_placed = false;
        let present_len = present_len.min(nodes.len());
        let exiting_any = !scene.exiting().is_empty();
        for &i in live {
            if i >= nodes.len() {
                continue;
            }
            let is_present = i < present_len;
            let mut layout_text_in_place = false;
            let mut deferred_reflow = false;
            let mut node_text_changed = false;
            let mut has_inline_boxes = false;
            let (can_reflow, is_fixed_box) = {
                let node = &nodes[i];
                let dirty_reflow = is_present
                    && node.cold.text_ref().is_some_and(|tn| {
                        tn.spec.cold.live_reflow
                            && tn.spec.cold.live.as_ref().is_some_and(|live| {
                                live.is_dirty(node.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.live_text_seen))
                            })
                    })
                    && scene.contains(node.id)
                    && !(exiting_any && matches!(scene.phase(node.id), Some(PresencePhase::Exiting { .. })))
                    && taffy.mounted_node_index(node.id.0) == Some(i);
                (dirty_reflow, dirty_reflow && fixed_taffy_box(taffy, &nodes[..present_len], i))
            };
            {
                let node = &mut nodes[i];
                let live_dirty = node.cold.text_ref().is_some_and(|tn| {
                    tn.spec.cold.live.as_ref().is_some_and(|live| {
                        live.is_dirty(node.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.live_text_seen))
                    })
                });
                if live_dirty
                    && !crate::runtime::selectable::freeze::suppress_frozen_live_node(frozen_texts, node)
                    && let Some(ex) = node.cold.extra_mut()
                    && let Some(tn) = ex.text.as_mut()
                    && let Some(live) = tn.spec.cold.live.clone()
                {
                    let spec = &mut tn.spec;
                    let cold = &mut *ex.cold;
                    let rare = &mut *cold.rare;
                    let seen = &mut rare.live_text_seen;
                    // Commit builds nodes unread and flatten seeds reflowing text; the first read
                    // after a build only attaches the node and must not snap the commit's springs.
                    let attached = seen.is_some();
                    if let Some((live_text, instant)) = live.read_mode(seen) {
                        if spec.source_text() != &*live_text {
                            if !spec.cold.live_reflow && rare.live_placeholder.is_none() {
                                let (single_line_size, single_line_baseline) = (!spec.wrap && cold.elided.is_none())
                                    .then(|| {
                                        let TextLayout::Single(l) = tn.layout.as_ref()? else { return None };
                                        Some((
                                            Some((
                                                scale.to_bits(),
                                                tn.epoch,
                                                super::super::commit::text_layout::text_width(l.full_width()) / scale,
                                                super::super::commit::text_layout::clamped_height(l, spec, scale) / scale,
                                            )),
                                            l.get(0).map(|line| line.metrics().baseline / scale).filter(|b| b.is_finite()),
                                        ))
                                    })
                                    .flatten()
                                    .unwrap_or((None, None));
                                rare.live_placeholder = Some(Box::new(crate::runtime::types::LivePlaceholder {
                                    content: spec.content.as_str().to_owned(),
                                    shape: spec.shape(),
                                    inline_boxes: spec.cold.inline_boxes.clone(),
                                    single_line_size,
                                    single_line_baseline,
                                }));
                            }
                            let cur_epoch = text.text_epoch();
                            let old_metrics = (can_reflow && !is_fixed_box && tn.epoch == cur_epoch && cold.elided.is_none())
                                .then(|| single_line_metrics(tn.layout.as_ref(), spec, scale))
                                .flatten();
                            spec.replace_content(crate::el::TextStr::from(&*live_text));
                            spec.remap_inline_boxes_for_live();
                            spec.apply_case();
                            node_text_changed = true;
                            has_inline_boxes = !spec.cold.inline_boxes.is_empty();
                            let plain_single = !spec.wrap && !spec.truncate && spec.max_lines == 0 && !has_inline_boxes && spec.cold.font_features.is_empty() && spec.cold.mono_tab_columns == crate::text::DEFAULT_MONO_TAB_COLUMNS && spec.cold.line_height_mode == crate::text::LineHeightMode::Relative;
                            if plain_single {
                                let tabular_ok = spec.cold.text_indent == 0.0 && spec.cold.hanging_indent.is_none() && spec.cold.line_layouts.is_empty()
                                    && spec.dir() != crate::text::TextDir::Fixed(crate::el::Flow::Rtl);
                                if tabular_ok {
                                    let layout = text.layout_live_tabular_into(&spec.content, spec.style, scale, &mut rare.tabular_layout);
                                    tn.layout = Some(TextLayout::Single(layout));
                                } else {
                                    rare.tabular_layout = None;
                                    tn.layout = Some(TextLayout::Single(text.layout_live(&spec.content, spec.style, scale)));
                                }
                                tn.epoch = text.text_epoch();
                                if can_reflow && !is_fixed_box {
                                    let new_metrics = single_line_metrics(tn.layout.as_ref(), spec, scale);
                                    if old_metrics.is_none() || old_metrics != new_metrics {
                                        self.live_text_reflows.push(super::super::commit::live_size::LiveTextReflow {
                                            id: node.id,
                                            instant,
                                            snap_only: false,
                                        });
                                    } else if instant && attached && scene.store().running() {
                                        self.live_text_reflows.push(super::super::commit::live_size::LiveTextReflow {
                                            id: node.id,
                                            instant: true,
                                            snap_only: true,
                                        });
                                    }
                                }
                            } else if can_reflow && !is_fixed_box {
                                // Defer re-wrapping/elision until after Taffy assigns the new box width.
                                rare.tabular_layout = None;
                                cold.elided = None;
                                tn.layout = None;
                                deferred_reflow = true;
                                self.live_text_reflows.push(super::super::commit::live_size::LiveTextReflow {
                                    id: node.id,
                                    instant,
                                    snap_only: false,
                                });
                            } else {
                                rare.tabular_layout = None;
                                layout_text_in_place = true;
                            }
                        } else if can_reflow && instant && attached && scene.store().running() {
                            self.live_text_reflows.push(super::super::commit::live_size::LiveTextReflow {
                                id: node.id,
                                instant: true,
                                snap_only: true,
                            });
                        }
                    }
                }
                if node_text_changed {
                    mutated = true;
                    node.epoch = crate::runtime::paint_keep::next_epoch();
                    if !node.is_secure() && scene.contains(node.id) {
                        text_changed = true;
                    }
                }
                if layout_text_in_place {
                    super::super::commit::relayout::lay_out_live_text_in_place(text, node, tables, scale);
                }
            }
            if node_text_changed
                && has_inline_boxes
                && !deferred_reflow
                && is_present
                && taffy.mounted_node_index(nodes[i].id.0) == Some(i)
            {
                super::super::commit::inline::place_inline_children_live(
                    taffy,
                    text,
                    &mut nodes[..present_len],
                    tables,
                    scene,
                    i,
                    scale,
                );
                inline_placed = true;
            }
            let node = &mut nodes[i];
            let Some(ex) = node.cold.extra_mut() else { continue };
            let Some(cold) = ex.cold.get_mut_if_some() else { continue };
            let Some(rare) = cold.rare.get_mut_if_some() else { continue };
            for bound in &mut rare.live {
                let (op, active_now) = bound.read(&self.live_clock, clock);
                active |= active_now;
                mutated |= active_now || op.is_some();
                let Some(op) = op else { continue };
                let (enter, leave) = (bound.enter, bound.leave);
                use crate::live::{LatchOp, LiveValue, Property};
                fn apply<T: rune_motion::Animatable + Copy>(
                    scene: &mut Scene,
                    id: NodeId,
                    prop: Prop<T>,
                    enter: Option<rune_motion::Anim>,
                    leave: Option<rune_motion::Anim>,
                    decode: impl Fn(u128) -> T,
                    op: LatchOp,
                    choose_leave: impl Fn(Option<T>, T) -> bool,
                ) {
                    match op {
                        LatchOp::Snap(bits) => scene.snap(id, prop, decode(bits)),
                        LatchOp::Set(bits) => {
                            let v = decode(bits);
                            let anim = if choose_leave(scene.get(id, prop), v) { leave.or(enter) } else { enter };
                            match anim {
                                Some(a) => scene.animate(id, prop, v, a),
                                None => scene.set(id, prop, v),
                            }
                        }
                        LatchOp::Moving { to, velocity } => {
                            let v = decode(to);
                            // The velocity's lanes as published, unclamped.
                            let vel = T::read_lanes(&[0, 1, 2, 3].map(|l| f32::decode(velocity >> (32 * l))));
                            let anim = if choose_leave(scene.get(id, prop), v) { leave.or(enter) } else { enter };
                            match anim {
                                Some(a) => scene.animate_with_velocity(id, prop, v, vel, a),
                                None => scene.set(id, prop, v),
                            }
                        }
                        LatchOp::Pulse { active, rest, hold } => {
                            let rest_v = decode(rest);
                            let Some(enter_s) = enter else {
                                scene.set(id, prop, rest_v);
                                return;
                            };
                            let active_v = decode(active);
                            let leave_s = leave.unwrap_or(enter_s);
                            scene.animate(id, prop, active_v, enter_s);
                            scene.animate(id, prop, rest_v, rune_motion::Anim { delay: (hold as f32).max(1e-4), ..leave_s });
                        }
                    }
                }
                match bound.property {
                    Property::Opacity => apply(
                        scene, node.id, prop::OPACITY, enter, leave,
                        |b| f32::decode(b).clamp(0.0, 1.0), op,
                        |cur, to| cur.is_some_and(|c| to < c),
                    ),
                    Property::Blur => apply(
                        scene, node.id, prop::BLUR, enter, leave,
                        |b| f32::decode(b).max(0.0), op,
                        |cur, to| cur.is_some_and(|c| to < c),
                    ),
                    Property::MotionBlur => apply(
                        scene, node.id, P_MOTION_BLUR, enter, leave,
                        |b| { let [x, y] = <[f32; 2]>::decode(b); rune_motion::Vec2::new(x, y) }, op,
                        |_, _| false,
                    ),
                    Property::MotionBlurAffine => apply(
                        scene, node.id, P_MOTION_BLUR_AFFINE, enter, leave,
                        |b| rune_motion::Corners(<[f32; 4]>::decode(b)), op,
                        |_, _| false,
                    ),
                    Property::Scale => apply(
                        scene, node.id, prop::SCALE, enter, leave,
                        |b| f32::decode(b).max(0.0), op,
                        |cur, to| cur.is_some_and(|c| to < c),
                    ),
                    Property::WidthFrac => apply(
                        scene, node.id, P_W_FRAC, enter, leave,
                        |b| f32::decode(b).max(0.0), op,
                        |cur, to| cur.is_some_and(|c| to < c),
                    ),
                    Property::HeightFrac => apply(
                        scene, node.id, P_H_FRAC, enter, leave,
                        |b| f32::decode(b).max(0.0), op,
                        |cur, to| cur.is_some_and(|c| to < c),
                    ),
                    Property::Rotation => apply(
                        scene, node.id, prop::ROTATION, enter, leave,
                        f32::decode, op,
                        |_, _| false,
                    ),
                    Property::RotateY => apply(
                        scene, node.id, P_ROTATE_Y, enter, leave,
                        |b| { let v = f32::decode(b); if v.is_finite() { v } else { 0.0 } }, op,
                        |_, _| false,
                    ),
                    Property::Offset => apply(
                        scene, node.id, prop::OFFSET, enter, leave,
                        |b| { let [x, y] = <[f32; 2]>::decode(b); rune_motion::Vec2::new(x, y) }, op,
                        |_, _| false,
                    ),
                    Property::Trim => apply(
                        scene, node.id, P_TRIM, enter, leave,
                        |b| { let [s, e] = <[f32; 2]>::decode(b); rune_motion::Vec2::new(s, e) }, op,
                        |_, _| false,
                    ),
                    Property::IconProgress => apply(
                        scene, node.id, P_ICON_PROGRESS, enter, leave,
                        |b| f32::decode(b).clamp(0.0, 1.0), op,
                        |cur, to| cur.is_some_and(|c| to < c),
                    ),
                    Property::Fill | Property::TextColor | Property::Border | Property::Shadow | Property::GradientTop | Property::GradientBottom => {
                        let bits = match op {
                            LatchOp::Snap(b) | LatchOp::Set(b) | LatchOp::Moving { to: b, .. } | LatchOp::Pulse { rest: b, .. } => b,
                        };
                        // The renderer uses the exact authored colour after its track settles.
                        let c = Color::decode(bits);
                        let p = match bound.property {
                            Property::Fill => { node.vis.fill = c; P_FILL }
                            Property::TextColor => {
                                if let Some(tn) = ex.text.as_mut() { if tn.spec.color != c { tn.spec.color = c; } }
                                else if node.vis.icon.as_ref().is_some_and(|(_, ic)| *ic != c) && let Some((_, ic)) = &mut node.vis.cold_mut().icon { *ic = c; }
                                P_TEXT
                            }
                            Property::Border => { node.vis.set_border_color(c); P_BORDER }
                            Property::Shadow => {
                                if node.vis.shadows.first().is_some_and(|s| s.color != c) { node.vis.cold_mut().shadows[0].color = c; }
                                P_SHADOWS[0]
                            }
                            _ => {
                                let k = usize::from(bound.property == Property::GradientBottom);
                                if node.vis.gradient.as_deref().is_some_and(|g| g[k] != c)
                                    && let Some(g) = node.vis.cold_mut().gradient.as_deref_mut() { g[k] = c; }
                                P_GRADIENT[k]
                            }
                        };
                        apply(scene, node.id, p, enter, leave, Color::decode, op, |_, _| false);
                    }
                    Property::RangeValue => {
                        // Assistive technology hears where a smoothed value lands, not each spring step.
                        let bits = match op {
                            LatchOp::Snap(b) | LatchOp::Set(b) | LatchOp::Moving { to: b, .. } | LatchOp::Pulse { rest: b, .. } => b,
                        };
                        let v = f64::from(f32::decode(bits));
                        if let Some(r) = cold.a11y.more.as_deref_mut().and_then(|m| m.range.as_mut())
                            && r.value != v
                        {
                            r.value = v;
                            text_changed |= scene.contains(node.id);
                        }
                    }
                    Property::Width | Property::Height => {
                        let is_height = bound.property == Property::Height;
                        let sanitize = super::super::commit::live_size::sanitize_live_size;
                        if enter.is_none() {
                            let bits = match op {
                                LatchOp::Snap(b) | LatchOp::Set(b) | LatchOp::Moving { to: b, .. } | LatchOp::Pulse { rest: b, .. } => b,
                            };
                            if let Some(v) = sanitize(f32::decode(bits)) {
                                self.live_size_patches.push(super::super::commit::live_size::LiveSizePatch { id: node.id, is_height, value: v });
                            }
                        } else {
                            let prop = if is_height { P_LIVE_H } else { P_LIVE_W };
                            let fallback = scene.get(node.id, prop).unwrap_or(if is_height { node.local.h } else { node.local.w });
                            let valid = match op {
                                LatchOp::Snap(b) | LatchOp::Set(b) | LatchOp::Moving { to: b, .. } => sanitize(f32::decode(b)).is_some(),
                                LatchOp::Pulse { active: a, rest: r, .. } => sanitize(f32::decode(a)).is_some() && sanitize(f32::decode(r)).is_some(),
                            };
                            if valid {
                                apply(
                                    scene, node.id, prop, enter, leave,
                                    |b| sanitize(f32::decode(b)).unwrap_or(fallback), op,
                                    |cur, to| cur.is_some_and(|c| to < c),
                                );
                                self.live_size_springs = true;
                                if let Some(v) = scene.get(node.id, prop).and_then(sanitize) {
                                    self.live_size_patches.push(super::super::commit::live_size::LiveSizePatch { id: node.id, is_height, value: v });
                                }
                            }
                        }
                    }
                    Property::Rect => {
                        let frame_of = |b| {
                            let [x, y, w, h] = <[f32; 4]>::decode(b);
                            MRect::new(x, y, w.max(0.0), h.max(0.0))
                        };
                        match (op, enter) {
                            (LatchOp::Snap(b) | LatchOp::Pulse { rest: b, .. }, _) | (LatchOp::Set(b) | LatchOp::Moving { to: b, .. }, None) => {
                                scene.land_frame(node.id, frame_of(b));
                            }
                            (LatchOp::Set(b) | LatchOp::Moving { to: b, .. }, Some(spring)) => {
                                scene.set_frame(node.id, frame_of(b), LayoutAnim::new(spring));
                            }
                        }
                    }
                }
            }
        }
        if text_changed {
            self.live_text_gen = self.live_text_gen.wrapping_add(1);
        }
        if inline_placed {
            self.live_layout_gen = self.live_layout_gen.wrapping_add(1);
        }
        self.last_latch_mutated = mutated || !self.live_text_reflows.is_empty();
        self.live.latch_end(active)
    }
}

/// Unwrapped `(width_bits, height_bits, baseline_bits)` for comparing single-line `live_text_reflow`
/// updates so same-box ticks stay on the zero-layout fast path.
#[inline]
fn single_line_metrics(
    layout: Option<&TextLayout>,
    spec: &TextSpec,
    scale: f32,
) -> Option<(u32, u32, Option<u32>)> {
    let TextLayout::Single(l) = layout? else { return None };
    let w = super::super::commit::text_layout::text_width(l.full_width()) / scale;
    let h = super::super::commit::text_layout::clamped_height(l, spec, scale) / scale;
    let b = l.get(0).map(|line| line.metrics().baseline / scale).filter(|b| b.is_finite());
    Some((w.to_bits(), h.to_bits(), b.map(f32::to_bits)))
}

/// True when `nodes[i]` has definite pixel width and height and sits outside baseline alignment,
/// so changing its text cannot alter Taffy geometry or sibling positions.
#[inline]
fn fixed_taffy_box(taffy: &LayoutEngine, nodes: &[Node], i: usize) -> bool {
    let Some(node) = nodes.get(i) else { return false };
    let Some(st) = taffy.mounted_style(node.id.0, node.taffy) else { return false };
    let sz = st.size();
    if !super::super::commit::live_size::is_fixed_length(sz.width)
        || !super::super::commit::live_size::is_fixed_length(sz.height)
        || st.aspect_ratio().is_some()
        || st.align_self() == Some(taffy::style::AlignSelf::BASELINE)
    {
        return false;
    }
    node.parent().is_none_or(|p| {
        nodes
            .get(p)
            .and_then(|pn| taffy.mounted_style(pn.id.0, pn.taffy))
            .is_some_and(|pst| {
                taffy::style::FlexboxContainerStyle::align_items(pst) != taffy::style::AlignItems::BASELINE
            })
    })
}

impl RuntimeCore {
    /// The window's live wake: another thread tells it to get the window's next frame drawn.
    #[inline]
    pub(crate) fn live_wake(&self) -> &Arc<crate::live::Wake> { self.frame.live.waker() }

    /// Install before the first frame. Live updates use this separate coalesced wake lane.
    pub(crate) fn set_live_waker(&mut self, waker: Waker) {
        for sub in self.frame.live_subscriptions.values() { sub.active.store(false, Ordering::Release); }
        self.frame.live_subscriptions.clear();
        self.frame.live.replace_waker(waker);
        self.commit.retained.refresh_waker(self.frame.live.waker());
        if self.text.async_fallbacks_enabled() {
            self.enable_async_system_fallbacks();
        }
        self.subscribe_live();
    }

    pub(crate) fn set_live_visible(&mut self, app: &mut dyn AppDriver, visible: bool) {
        let changed = visible != self.frame.live.visible();
        self.frame.live.set_visible(visible);
        if !visible {
            self.motion.clear_loop_wake();
            self.edit.caret_blink.deactivate();
        }
        // The window's own setup shows and hides it before the first frame; the app hears the
        // changes after that (`App::on_visibility`), and its poll runs once to read
        // `Tx::window_visible`, which a window that stops drawing wouldn't otherwise run.
        if changed && self.commit.commits > 0 && app.has_poll() { self.schedule_wakes([std::time::Duration::ZERO]); }
        if changed && self.commit.commits > 0 && app.has_on_visibility() {
            let (mut one, stall) = self.begin_update(app);
            if self.panic_recovery_enabled() {
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| app.on_visibility(visible, &mut one))) {
                    Ok(()) => { self.finish_update(app, stall, one, true, false); }
                    Err(payload) => {
                        drop(one);
                        stall.end_named("on_visibility");
                        self.handle_caught_panic(app, panic_recovery::PanicPhase::Handler, payload);
                    }
                }
            } else {
                app.on_visibility(visible, &mut one);
                self.finish_update(app, stall, one, true, false);
            }
        }
    }
    /// What asks for this runtime's next frame as a live value does, from any thread.
    #[inline]
    pub(crate) fn live_notifier(&self) -> impl FnOnce() + Send + 'static {
        let wake = self.frame.live.waker().clone();
        move || wake.notify()
    }
    #[inline]
    pub(crate) fn live_visible(&self) -> bool { self.frame.live.visible() }
    #[inline]
    pub fn live_pending(&self) -> bool {
        self.frame.live.pending()
    }

    #[inline]
    pub(in crate::runtime) fn subscribe_live(&mut self) {
        let lists = self.tree.node_lists(self.commit.commit_gen());
        self.frame.subscribe_live(&mut self.tree.nodes, &lists.live, self.tree.has_live_pixels, &self.scene, self.clock);
    }

    /// Clear before this frame reads anything a source publishes (a picture's size for layout,
    /// a bound value): a concurrent publication either lands in this frame or keeps a wake for
    /// the next. Never clear after reading (lost wake race). Hidden hosts keep the wake for show.
    #[inline]
    pub(crate) fn take_live_wake(&mut self) -> bool { self.frame.live.take() }

    #[inline]
    pub(in crate::runtime) fn latch_live(&mut self, pending: bool) -> bool {
        let lists = self.node_lists();
        let present_len = self.commit.memo.present_len.min(self.tree.nodes.len());
        self.frame.latch_live(&mut self.tree.nodes, &mut self.tree.tables, present_len, &lists.live, &self.edit.selectable.frozen_texts, &mut self.scene, &mut self.text, &mut self.commit.layout, self.env.scale, self.clock, pending)
    }
}

#[cfg(test)]
#[path = "live_latch_tests.rs"]
mod tests;
