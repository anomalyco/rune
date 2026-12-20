//! Shared builder state, event wiring, and keyboard handlers for headless
//! [`TimeField`](super::TimeField), [`DateField`](super::DateField), and
//! [`DateTimeField`](super::DateTimeField).

use std::any::Any;
use std::cell::RefCell;
use std::rc::{Rc, Weak};

use rune::{
    BoolHandler, El, Key, KeyEvent, KeyHandler, StateAccess, StepHandler, Tx, TxHandler,
    ValueHandler, row, text,
};

struct PasteEntry {
    prefix: Rc<str>,
    mount_gen: u64,
    live: Vec<(Weak<()>, Rc<dyn Any>)>,
}

impl PasteEntry {
    fn has_live(&self) -> bool {
        self.live.iter().any(|(token, _)| token.strong_count() > 0)
    }

    fn prune_dead(&mut self) -> bool {
        self.live.retain(|(token, _)| token.strong_count() > 0);
        !self.live.is_empty()
    }
}

#[derive(Default)]
struct LivePasteSlot {
    next_gen: u64,
    entries: Vec<PasteEntry>,
}

/// Per-field-instance live paste anchor owned by each segmented field state.
///
/// Tracks still-alive wired, writable `WiringInner<B>` registrations per key prefix without any
/// global map. Each registration moves an `Rc<()>` token into its `seg_row`'s `on_unmount_any`
/// closure and appends `(Weak<()>, wiring)` to the prefix's `live` stack, keeping the newest
/// still-alive registration active. Dropping a same-key wired dry render (such as a
/// non-committing measurement pass) leaves the mounted field's token intact; dropping or
/// disarming the mounted element's `on_unmount` handler (such as transitioning to unwired under
/// the same key) expires its token; unwired builds leave the slot untouched; and `on_unmount_any`
/// removes an entry only when both `prefix` and `mount_gen` match.
#[derive(Clone, Default)]
pub(crate) struct PasteSlot(Rc<RefCell<LivePasteSlot>>);

impl core::fmt::Debug for PasteSlot {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("PasteSlot(..)")
    }
}

impl PasteSlot {
    fn register_live(&self, prefix: &Rc<str>, wiring: Rc<dyn Any>, live: Weak<()>) -> u64 {
        let mut guard = self.0.borrow_mut();
        guard.entries.retain_mut(PasteEntry::prune_dead);
        if let Some(entry) = guard
            .entries
            .iter_mut()
            .find(|e| e.prefix.as_ref() == prefix.as_ref())
        {
            entry.live.push((live, wiring));
            return entry.mount_gen;
        }
        guard.next_gen = guard.next_gen.wrapping_add(1);
        let mount_gen = guard.next_gen;
        guard.entries.push(PasteEntry {
            prefix: Rc::clone(prefix),
            mount_gen,
            live: vec![(live, wiring)],
        });
        mount_gen
    }

    fn clear_prefix(&self, prefix: &str) {
        self.0
            .borrow_mut()
            .entries
            .retain_mut(|e| e.prefix.as_ref() != prefix && e.prune_dead());
    }

    fn downgrade(&self) -> Weak<RefCell<LivePasteSlot>> {
        Rc::downgrade(&self.0)
    }

    #[cfg(test)]
    pub(crate) fn entry_count(&self) -> usize {
        self.0.borrow().entries.len()
    }
}

fn unmount_paste_slot(slot: &Weak<RefCell<LivePasteSlot>>, prefix: &str, mount_gen: u64) {
    if let Some(rc) = slot.upgrade() {
        rc.borrow_mut().entries.retain_mut(|e| {
            (e.prefix.as_ref() != prefix || e.mount_gen != mount_gen) && e.prune_dead()
        });
    }
}

fn latest_live_wiring<B: FieldBackend>(
    slot: &Weak<RefCell<LivePasteSlot>>,
    prefix: &str,
    captured_gen: u64,
) -> Option<Rc<WiringInner<B>>> {
    let rc = slot.upgrade()?;
    let any = {
        let guard = rc.borrow();
        let entry = guard
            .entries
            .iter()
            .find(|e| e.prefix.as_ref() == prefix && e.mount_gen == captured_gen)?;
        let (_, wiring) = entry.live.iter().rev().find(|(token, _)| token.strong_count() > 0)?;
        Rc::clone(wiring)
    };
    Rc::downcast::<WiringInner<B>>(any).ok()
}

fn is_prefix_segment_focused<B: FieldBackend>(backend: &B, prefix: &str, tx: &Tx) -> bool {
    let Some(suffix) = tx
        .focused()
        .and_then(|key| key.strip_prefix(prefix))
        .and_then(|rest| rest.strip_prefix('-'))
    else {
        return false;
    };
    backend.segments().into_iter().any(|seg| seg.key_suffix() == suffix)
}

use super::bind::{ValueFn, notify, notify_change};
use super::keys::{SegmentKey, SegmentOps, handle_segment_key};
use super::labels::DateLabels;
use super::machine::{
    Change, DateSegment, DateTimeSegment, FormattedSegment, SegmentEditEvent, SegmentEditPhase,
    SegmentState, TimeSegment, apply_no_effect, decorate_segment, neighbor, seg_key,
    step_segment_phase,
};
use crate::{Lens, StrHandler};

pub(super) type RenderSegmentFn<Seg> = Box<dyn Fn(SegmentState<'_, Seg>) -> El>;

pub(super) trait FieldSegment: SegmentKey + 'static {
    fn seg_label(self) -> &'static str;
    fn seg_label_with(self, labels: &DateLabels) -> &str;
}

impl FieldSegment for DateSegment {
    fn seg_label(self) -> &'static str { self.label() }
    fn seg_label_with(self, labels: &DateLabels) -> &str { labels.date_segment_label(self) }
}
impl FieldSegment for TimeSegment {
    fn seg_label(self) -> &'static str { self.label() }
    fn seg_label_with(self, labels: &DateLabels) -> &str { labels.time_segment_label(self) }
}
impl FieldSegment for DateTimeSegment {
    fn seg_label(self) -> &'static str { self.label() }
    fn seg_label_with(self, labels: &DateLabels) -> &str { labels.date_time_segment_label(self) }
}

pub(super) struct FieldCommon<State, Value, Seg: Copy + Eq> {
    pub(super) state: State,
    pub(super) key: Option<String>,
    pub(super) min: Option<Value>,
    pub(super) max: Option<Value>,
    pub(super) allow_empty: bool,
    pub(super) label: Option<String>,
    pub(super) labels: Option<DateLabels>,
    pub(super) description: Option<String>,
    pub(super) invalid: bool,
    pub(super) read_only: bool,
    pub(super) disabled: bool,
    pub(super) lens: Option<Lens<State>>,
    pub(super) on_change: Option<ValueFn<Value>>,
    pub(super) on_commit: Option<ValueFn<Value>>,
    pub(super) on_paste_rejected: Option<StrHandler>,
    pub(super) on_focus_change: Option<BoolHandler>,
    pub(super) on_key: Option<KeyHandler>,
    pub(super) container: Option<El>,
    pub(super) segments_container: Option<El>,
    pub(super) leading: Option<El>,
    pub(super) render_segment: Option<RenderSegmentFn<Seg>>,
}

impl<State, Value, Seg: FieldSegment> FieldCommon<State, Value, Seg> {
    pub(super) fn new(state: State) -> Self {
        Self {
            state,
            key: None,
            min: None,
            max: None,
            allow_empty: true,
            label: None,
            labels: None,
            description: None,
            invalid: false,
            read_only: false,
            disabled: false,
            lens: None,
            on_change: None,
            on_commit: None,
            on_paste_rejected: None,
            on_focus_change: None,
            on_key: None,
            container: None,
            segments_container: None,
            leading: None,
            render_segment: None,
        }
    }

    pub(super) fn build_segment<B: FieldBackend<Seg = Seg>>(
        &self,
        wire: Option<&SegmentFieldWiring<B>>,
        seg: Seg,
        fmt: FormattedSegment,
        prefix: &str,
        active_seg: Option<Seg>,
        show_invalid: bool,
    ) -> El {
        let active = !self.disabled && active_seg == Some(seg);
        let key = seg_key(prefix, seg.key_suffix());
        let label = self.labels.as_ref().map_or(seg.seg_label(), |l| seg.seg_label_with(l));
        let (inv, ro, off) = (show_invalid, self.read_only, self.disabled);
        let visual = match &self.render_segment {
            Some(f) => f(SegmentState {
                segment: seg,
                key: &key,
                label,
                display: &fmt.display,
                placeholder: fmt.placeholder,
                active,
                invalid: inv,
                read_only: ro,
                disabled: off,
                range: fmt.range,
                a11y_value: &fmt.a11y_value,
            }),
            None => row().child(text(fmt.display).unselectable().a11y_hidden()),
        };
        let seg_el = decorate_segment(visual, key, label, fmt.a11y_value, fmt.range, inv, ro, off);
        match (wire, &self.on_key) {
            (Some(w), _) => w.bind_segment(seg_el, seg),
            (None, Some(hook)) if !off => seg_el.on_key_handler(hook.clone()),
            _ => seg_el,
        }
    }

    pub(super) fn finish_container<B: FieldBackend<State = State>>(
        &mut self,
        prefix: &str,
        show_invalid: bool,
        mut seg_row: El,
        trailing: Option<El>,
        wire: Option<&SegmentFieldWiring<B>>,
    ) -> El {
        if self.lens.is_some() {
            let slot = B::paste_slot(&self.state);
            if !self.disabled
                && !self.read_only
                && let Some(w) = wire
            {
                let mount_token = Rc::new(());
                let this_gen = slot.register_live(
                    &w.0.prefix,
                    Rc::clone(&w.0) as Rc<dyn Any>,
                    Rc::downgrade(&mount_token),
                );
                let slot_unmount = slot.downgrade();
                let unmount_prefix = Rc::clone(&w.0.prefix);
                seg_row = seg_row.on_unmount_any(move |tx| {
                    let _keep_alive = &mount_token;
                    tx.live_only();
                    unmount_paste_slot(&slot_unmount, &unmount_prefix, this_gen);
                });
            } else {
                slot.clear_prefix(prefix);
            }
        }
        let (container, off) = (self.container.take().unwrap_or_else(row), self.disabled);
        let mut box_el = container.role("group").invalid(show_invalid).disabled(off).a11y_hit_box();
        if let Some(key) = self.key.take()
            && box_el.key_ref().is_none()
        {
            box_el = box_el.key(key);
        }
        if let Some(label) = self.label.as_ref() {
            box_el = box_el.label(label.clone());
        }
        if let Some(desc) = self.description.take() {
            box_el = box_el.description(desc);
        }
        let leading = self.leading.take();
        box_el = box_el.children(leading.into_iter().chain([seg_row]).chain(trailing));
        if let Some(w) = wire {
            box_el = w.bind_container(box_el, self.on_focus_change.take());
        } else if !self.disabled
            && let Some(cb) = self.on_focus_change.take()
        {
            box_el = box_el.on_focus_within_change_handler(cb);
        }
        box_el
    }
}

macro_rules! impl_segmented_field_builders {
    ($State:ty, $Value:ty, $Seg:ty) => {
        #[doc = concat!("Reference to the snapshot [`", stringify!($State), "`] passed to [`Self::new`].")]
        pub fn state_ref(&self) -> &$State { &self.common.state }
        /// Whether the builder was explicitly marked invalid.
        pub fn is_marked_invalid(&self) -> bool { self.common.invalid }
        /// Sets an explicit key prefix for this field and its inner segments.
        pub fn key(mut self, key: impl Into<String>) -> Self { self.common.key = Some(key.into()); self }
        /// Sets the inclusive minimum valid value.
        pub fn min(mut self, min: $Value) -> Self { self.common.min = Some(min); self }
        /// Sets the inclusive maximum valid value.
        pub fn max(mut self, max: $Value) -> Self { self.common.max = Some(max); self }
        /// Sets both inclusive minimum and maximum bounds.
        pub fn range(self, range: std::ops::RangeInclusive<$Value>) -> Self { self.min(*range.start()).max(*range.end()) }
        /// Whether clearing a segment produces `None` (default `true`).
        pub fn allow_empty(mut self, allow: bool) -> Self { self.common.allow_empty = allow; self }
        /// Accessible name for the `role="group"` container.
        pub fn label(mut self, label: impl Into<String>) -> Self { self.common.label = $crate::nonblank(label); self }
        /// Supplies localized accessible labels and placeholder text for segments and the calendar popover.
        pub fn labels(mut self, labels: $crate::date_time::DateLabels) -> Self { self.common.labels = Some(labels); self }
        /// Accessible description for the `role="group"` container.
        pub fn description(mut self, description: impl Into<String>) -> Self { self.common.description = $crate::nonblank(description); self }
        /// Marks the field invalid in addition to internal validation.
        pub fn invalid(mut self, invalid: bool) -> Self { self.common.invalid = invalid; self }
        /// Keeps focus and navigation while refusing edits, stepping, and clearing.
        pub fn read_only(mut self, read_only: bool) -> Self { self.common.read_only = read_only; self }
        /// Disables the field and strips all input and assistive handlers.
        pub fn disabled(mut self, disabled: bool) -> Self { self.common.disabled = disabled; self }
        #[doc = concat!("Called whenever the accepted [`", stringify!($Value), "`] changes.")]
        pub fn on_change<S: 'static>(self, f: impl Fn(&mut S, Option<$Value>) + 'static) -> Self { self.on_change_tx(move |s: &mut S, v, _| f(s, v)) }
        /// [`Self::on_change`] with access to [`rune::Tx`].
        pub fn on_change_tx<S: 'static>(self, f: impl Fn(&mut S, Option<$Value>, &mut rune::Tx) + 'static) -> Self { self.on_change_handler($crate::date_time::bind::erase_notify(f)) }
        /// Installs a pre-erased change callback.
        pub fn on_change_handler(mut self, handler: $crate::Notify<Option<$Value>>) -> Self { self.common.on_change = Some(handler); self }
        /// Called when the user commits a value via Enter, blur, stepping, or assistive `SetValue`.
        pub fn on_commit<S: 'static>(self, f: impl Fn(&mut S, Option<$Value>) + 'static) -> Self { self.on_commit_tx(move |s: &mut S, v, _| f(s, v)) }
        /// [`Self::on_commit`] with access to [`rune::Tx`].
        pub fn on_commit_tx<S: 'static>(self, f: impl Fn(&mut S, Option<$Value>, &mut rune::Tx) + 'static) -> Self { self.on_commit_handler($crate::date_time::bind::erase_notify(f)) }
        /// Installs a pre-erased commit callback.
        pub fn on_commit_handler(mut self, handler: $crate::Notify<Option<$Value>>) -> Self { self.common.on_commit = Some(handler); self }
        /// Called with the raw clipboard text when a paste cannot be parsed or is rejected by a disabled-date constraint.
        pub fn on_paste_rejected<S: 'static>(self, f: impl Fn(&mut S, &str, &mut rune::Tx) + 'static) -> Self { self.on_paste_rejected_handler($crate::date_time::bind::erase_str(f)) }
        /// Installs a pre-erased [`crate::StrHandler`] invoked when a paste is rejected.
        pub fn on_paste_rejected_handler(mut self, handler: $crate::StrHandler) -> Self { self.common.on_paste_rejected = Some(handler); self }
        /// Called with `true` when focus enters the field and `false` when focus leaves it.
        pub fn on_focus_change<S: 'static>(self, f: impl Fn(&mut S, bool, &mut rune::Tx) + 'static) -> Self { self.on_focus_change_handler($crate::date_time::bind::erase_bool(f)) }
        /// Installs a pre-erased [`rune::BoolHandler`] for field focus-within changes.
        pub fn on_focus_change_handler(mut self, handler: rune::BoolHandler) -> Self { self.common.on_focus_change = Some(handler); self }
        /// Intercepts keys while any segment inside the field has focus (`El::on_key`).
        pub fn on_key<S: 'static>(self, f: impl Fn(&mut S, &rune::KeyEvent, &mut rune::Tx) -> bool + 'static) -> Self { self.on_key_handler($crate::date_time::bind::erase_key(f)) }
        /// Installs a pre-erased [`rune::KeyHandler`] for segment key interception.
        pub fn on_key_handler(mut self, handler: rune::KeyHandler) -> Self { self.common.on_key = Some(handler); self }
        /// Supplies a custom outer group container [`rune::El`] (defaults to unstyled `row()`).
        pub fn container(mut self, container: rune::El) -> Self { self.common.container = Some(container); self }
        /// Supplies a custom inner segments row [`rune::El`] (defaults to unstyled `row().key("segments")`).
        pub fn segments_container(mut self, container: rune::El) -> Self { self.common.segments_container = Some(container); self }
        /// Optional leading decorative slot placed before the segments row.
        pub fn leading(mut self, leading: rune::El) -> Self { self.common.leading = Some(leading); self }
        #[doc = concat!("Render-prop slot invoked for every visible [`", stringify!($Seg), "`].")]
        pub fn render_segment(mut self, render: impl Fn($crate::date_time::SegmentState<'_, $Seg>) -> rune::El + 'static) -> Self { self.common.render_segment = Some(Box::new(render)); self }
    };
}

macro_rules! impl_common_backend_ops {
    ($State:ty, $Value:ty, $Seg:ty) => {
        type State = $State;
        type Value = $Value;
        type Seg = $Seg;

        fn state_id(state: &$State) -> u64 {
            state.id
        }
        fn paste_slot(state: &$State) -> &$crate::date_time::wiring::PasteSlot {
            &state.paste
        }
        fn phase(state: &mut $State) -> &mut $crate::date_time::SegmentEditPhase<$Seg> {
            &mut state.phase
        }
        fn run_action(
            &self,
            state: &mut $State,
            action: $crate::date_time::wiring::SegAction<$Seg>,
        ) -> $crate::date_time::wiring::Outcome<$Value> {
            use $crate::date_time::wiring::SegAction as A;
            match action {
                A::Commit => Some(state.commit(&self.spec)),
                A::Step(seg, d) => Some(state.apply_step_and_clamp(seg, d, &self.spec)),
                A::Limit(seg, max) => Some(state.apply_limit_and_clamp(seg, max, &self.spec)),
                A::A11ySet(seg, target) => state.apply_a11y_set(seg, target, &self.spec),
            }
        }
    };
}

pub(super) use {impl_common_backend_ops, impl_segmented_field_builders};

pub(super) fn segments_row(container: Option<El>) -> El {
    let mut seg_row = container.unwrap_or_else(row);
    if seg_row.key_ref().is_none() {
        seg_row = seg_row.key("segments");
    }
    seg_row
}

/// What a segment action changed, and the value it commits, if any.
pub(super) type Outcome<V> = Option<(Change<V>, Option<V>)>;

#[derive(Clone, Copy)]
pub(super) enum SegAction<Seg> {
    Commit,
    Step(Seg, i32),
    Limit(Seg, bool),
    A11ySet(Seg, f64),
}

pub(super) trait FieldBackend: 'static {
    type State: 'static;
    type Value: Copy + 'static;
    type Seg: FieldSegment;

    fn state_id(state: &Self::State) -> u64;
    fn paste_slot(state: &Self::State) -> &PasteSlot;
    fn phase(state: &mut Self::State) -> &mut SegmentEditPhase<Self::Seg>;
    fn first_segment(&self) -> Self::Seg;
    fn segments(&self) -> Vec<Self::Seg>;
    fn supports_a11y_set(_seg: Self::Seg) -> bool {
        true
    }
    fn run_action(&self, state: &mut Self::State, a: SegAction<Self::Seg>) -> Outcome<Self::Value>;
    fn clear_segment(&self, state: &mut Self::State, seg: Self::Seg) -> Change<Self::Value>;
    fn apply_digit(&self, state: &mut Self::State, seg: Self::Seg, v: u32) -> Change<Self::Value>;
    fn is_separator(&self, seg: Self::Seg, text: &str) -> bool;
    fn is_auto_advanced_separator(&self, seg: Self::Seg, text: &str) -> bool {
        self.is_separator(seg, text)
    }
    fn digit_bounds(&self, state: &Self::State, seg: Self::Seg) -> Option<(u8, u32, u32, bool)>;
    fn alt_down(&self, _: StateAccess<'_>, _: &Lens<Self::State>, _: bool, _: &mut Tx) -> bool {
        false
    }
    fn period_text(
        &self,
        _s: StateAccess<'_>,
        _lens: &Lens<Self::State>,
        _seg: Self::Seg,
        _text: &str,
    ) -> Option<Change<Self::Value>> {
        None
    }
    fn apply_paste(&self, _state: &mut Self::State, _text: &str) -> Outcome<Self::Value> {
        None
    }
}

fn is_paste_key(ev: &KeyEvent) -> bool {
    let no_cmd = !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && !ev.mods.logo;
    if ev.key == Key::Insert && ev.mods.shift && no_cmd {
        return true;
    }
    if ev.mods.shift || ev.mods.alt {
        return false;
    }
    if ev.is_command('v') {
        return true;
    }
    matches!(&ev.key, Key::Text(t) if t.eq_ignore_ascii_case("v")) && (ev.mods.cmd || ev.mods.ctrl)
}

struct WiringInner<B: FieldBackend> {
    lens: Lens<B::State>,
    on_change: Option<ValueFn<B::Value>>,
    on_commit: Option<ValueFn<B::Value>>,
    on_paste_rejected: Option<StrHandler>,
    on_key: Option<KeyHandler>,
    backend: B,
    prefix: Rc<str>,
    read_only: bool,
    paste_slot: Weak<RefCell<LivePasteSlot>>,
}

impl<B: FieldBackend> WiringInner<B> {
    fn dispatch_action(&self, mut s: StateAccess<'_>, action: SegAction<B::Seg>, tx: &mut Tx) {
        let state = (self.lens)(s.reborrow());
        if let Some((changed, committed)) = self.backend.run_action(state, action) {
            notify(s, tx, changed, committed, &self.on_change, &self.on_commit);
        }
    }
}

pub(super) struct SegmentFieldWiring<B: FieldBackend>(Rc<WiringInner<B>>);

impl<B: FieldBackend> SegmentFieldWiring<B> {
    pub(super) fn from_common(
        common: &FieldCommon<B::State, B::Value, B::Seg>,
        prefix: &str,
        backend: B,
    ) -> Option<Self> {
        let lens = Rc::clone(common.lens.as_ref().filter(|_| !common.disabled)?);
        let paste_slot = B::paste_slot(&common.state).downgrade();
        Some(Self(Rc::new(WiringInner {
            lens,
            on_change: common.on_change.clone(),
            on_commit: common.on_commit.clone(),
            on_paste_rejected: common.on_paste_rejected.clone(),
            on_key: common.on_key.clone(),
            backend,
            prefix: Rc::from(prefix),
            read_only: common.read_only,
            paste_slot,
        })))
    }

    pub(super) fn lens(&self) -> &Lens<B::State> {
        &self.0.lens
    }

    pub(super) fn on_change(&self) -> Option<ValueFn<B::Value>> {
        self.0.on_change.clone()
    }

    pub(super) fn on_commit(&self) -> Option<ValueFn<B::Value>> {
        self.0.on_commit.clone()
    }

    pub(super) fn bind_container(&self, mut e: El, on_focus_change: Option<BoolHandler>) -> El {
        let first_key = seg_key(&self.0.prefix, self.0.backend.first_segment().key_suffix());
        let w = Rc::clone(&self.0);
        e = e
            .hit()
            .on_press(TxHandler::from_erased(move |s, tx| {
                let target = B::phase((w.lens)(s))
                    .active_segment()
                    .map(|seg| seg_key(&w.prefix, seg.key_suffix()))
                    .unwrap_or_else(|| first_key.clone());
                tx.focus(target, false);
            }))
            .role("group");

        let w = Rc::clone(&self.0);
        e.on_focus_within_change_handler(BoolHandler::from_erased(move |mut s, within, tx| {
            if !within {
                let phase = B::phase((w.lens)(s.reborrow()));
                let effects = step_segment_phase(phase, SegmentEditEvent::FieldBlurred);
                if !w.read_only && !effects.is_empty() {
                    w.dispatch_action(s.reborrow(), SegAction::Commit, tx);
                }
            }
            if let Some(cb) = &on_focus_change {
                cb.call(s, within, tx);
            }
        }))
    }

    pub(super) fn bind_segment(&self, mut e: El, seg: B::Seg) -> El {
        let w = Rc::clone(&self.0);
        e = e.on_focus_change_handler(BoolHandler::from_erased(move |s, focused, _tx| {
            let ev = if focused {
                SegmentEditEvent::SegmentFocused(seg)
            } else {
                SegmentEditEvent::SegmentBlurred(seg)
            };
            apply_no_effect(B::phase((w.lens)(s)), ev);
        }));

        let w = Rc::clone(&self.0);
        e = e.on_key_handler(KeyHandler::from_erased(move |mut s, ev, tx| {
            if let Some(hook) = &w.on_key
                && hook.call(s.reborrow(), ev, tx)
            {
                return true;
            }
            if is_paste_key(ev) {
                if !w.read_only {
                    let slot_weak = Weak::clone(&w.paste_slot);
                    let prefix = Rc::clone(&w.prefix);
                    let captured_gen = slot_weak.upgrade().and_then(|rc| {
                        rc.borrow()
                            .entries
                            .iter()
                            .find(|e| e.prefix.as_ref() == prefix.as_ref() && e.has_live())
                            .map(|e| e.mount_gen)
                    });
                    let orig_id = B::state_id((w.lens)(s.reborrow()));
                    if let Some(captured_gen) = captured_gen {
                        tx.read_clipboard_erased(move |mut s, content, tx| {
                            // Upgrade Weak + verify prefix, mount_gen, live token & focused
                            // prefix BEFORE resolving any lens so unmounting, disabling,
                            // unwiring, cross-mirror focus moves, or cross-window rendering can
                            // never leak or apply a stale paste.
                            let Some(latest) =
                                latest_live_wiring::<B>(&slot_weak, &prefix, captured_gen)
                            else {
                                return;
                            };
                            if latest.read_only
                                || !is_prefix_segment_focused(&latest.backend, &prefix, tx)
                            {
                                return;
                            }
                            let state = (latest.lens)(s.reborrow());
                            if B::state_id(state) != orig_id || !B::phase(state).is_focused() {
                                return;
                            }
                            let raw = content.text();
                            if let Some((changed, committed)) =
                                latest.backend.apply_paste(state, raw)
                            {
                                notify(
                                    s,
                                    tx,
                                    changed,
                                    committed,
                                    &latest.on_change,
                                    &latest.on_commit,
                                );
                            } else if let Some(cb) = &latest.on_paste_rejected {
                                cb(s, raw, tx);
                            }
                        });
                    }
                }
                return true;
            }
            let mut ops = FieldOps { s: &mut s, w: &w };
            handle_segment_key(&mut ops, ev, tx, seg)
        }));

        if !self.0.read_only {
            let w = Rc::clone(&self.0);
            e = e.on_step_handler(StepHandler::from_erased(move |s, delta, tx| {
                w.dispatch_action(s, SegAction::Step(seg, delta), tx);
            }));

            let w = Rc::clone(&self.0);
            e = e.on_step_limit_handler(BoolHandler::from_erased(move |s, to_max, tx| {
                w.dispatch_action(s, SegAction::Limit(seg, to_max), tx);
            }));

            if B::supports_a11y_set(seg) {
                let w = Rc::clone(&self.0);
                e = e.on_set_value_handler(ValueHandler::from_erased(move |s, target, tx| {
                    w.dispatch_action(s, SegAction::A11ySet(seg, target), tx);
                }));
            }
        }

        e
    }
}

struct FieldOps<'a, 's, B: FieldBackend> {
    s: &'a mut StateAccess<'s>,
    w: &'a WiringInner<B>,
}

impl<B: FieldBackend> SegmentOps for FieldOps<'_, '_, B> {
    type Seg = B::Seg;

    fn segments(&self) -> Vec<B::Seg> {
        self.w.backend.segments()
    }
    fn prefix(&self) -> &str {
        &self.w.prefix
    }
    fn read_only(&self) -> bool {
        self.w.read_only
    }
    fn phase(&mut self) -> &mut SegmentEditPhase<B::Seg> {
        B::phase((self.w.lens)(self.s.reborrow()))
    }
    fn step_segment(&mut self, seg: B::Seg, delta: i32, tx: &mut Tx) {
        self.w
            .dispatch_action(self.s.reborrow(), SegAction::Step(seg, delta), tx);
    }
    fn limit_segment(&mut self, seg: B::Seg, to_max: bool, tx: &mut Tx) {
        self.w
            .dispatch_action(self.s.reborrow(), SegAction::Limit(seg, to_max), tx);
    }
    fn clear_segment(&mut self, seg: B::Seg, tx: &mut Tx) {
        let st = (self.w.lens)(self.s.reborrow());
        apply_no_effect(B::phase(st), SegmentEditEvent::Settled(seg));
        let changed = self.w.backend.clear_segment(st, seg);
        notify_change(self.s.reborrow(), tx, changed, &self.w.on_change);
    }
    fn commit(&mut self, tx: &mut Tx) {
        self.w
            .dispatch_action(self.s.reborrow(), SegAction::Commit, tx);
    }
    fn is_separator(&self, seg: B::Seg, text: &str) -> bool {
        self.w.backend.is_separator(seg, text)
    }
    fn is_auto_advanced_separator(&self, seg: B::Seg, text: &str) -> bool {
        self.w.backend.is_auto_advanced_separator(seg, text)
    }
    fn digit_bounds(&mut self, seg: B::Seg) -> Option<(u8, u32, u32, bool)> {
        let state = (self.w.lens)(self.s.reborrow());
        self.w.backend.digit_bounds(state, seg)
    }
    fn apply_digit(&mut self, seg: B::Seg, value: u32, advance: bool, tx: &mut Tx) {
        let next = advance.then(|| neighbor(&self.segments(), seg, 1)).flatten();
        let state = (self.w.lens)(self.s.reborrow());
        let changed = self.w.backend.apply_digit(state, seg, value);
        if let Some(next) = next {
            apply_no_effect(B::phase(state), SegmentEditEvent::AutoAdvanced(next));
        }
        notify_change(self.s.reborrow(), tx, changed, &self.w.on_change);
        if let Some(next) = next {
            tx.focus(seg_key(self.prefix(), next.key_suffix()), true);
        }
    }
    fn alt_down(&mut self, tx: &mut Tx) -> bool {
        let w = self.w;
        B::alt_down(&w.backend, self.s.reborrow(), &w.lens, w.read_only, tx)
    }
    fn period_text(&mut self, seg: B::Seg, text: &str, tx: &mut Tx) -> bool {
        let w = self.w;
        let Some(changed) = w.backend.period_text(self.s.reborrow(), &w.lens, seg, text) else {
            return false;
        };
        notify_change(self.s.reborrow(), tx, changed, &self.w.on_change);
        true
    }
}
