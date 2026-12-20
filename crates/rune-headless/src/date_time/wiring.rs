//! Shared builder state, event wiring, and keyboard handlers for headless
//! [`TimeField`](super::TimeField), [`DateField`](super::DateField), and
//! [`DateTimeField`](super::DateTimeField).

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use rune::{
    BoolHandler, El, Key, KeyEvent, KeyHandler, StateAccess, StepHandler, Tx, TxHandler,
    ValueHandler, row, text,
};

struct PasteEntry {
    prefix: Rc<str>,
    mount_gen: u64,
    live: Vec<(Weak<()>, Rc<dyn ErasedWiring>)>,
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
    fn register_live(&self, prefix: &Rc<str>, wiring: Rc<dyn ErasedWiring>, live: Weak<()>) -> u64 {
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

fn latest_live_gen(slot: &Weak<RefCell<LivePasteSlot>>, prefix: &str) -> Option<u64> {
    let rc = slot.upgrade()?;
    let guard = rc.borrow();
    guard.entries.iter().find(|e| e.prefix.as_ref() == prefix && e.has_live()).map(|e| e.mount_gen)
}

#[inline(never)]
fn latest_live_wiring(slot: &Weak<RefCell<LivePasteSlot>>, prefix: &str, captured_gen: u64) -> Option<Rc<dyn ErasedWiring>> {
    let rc = slot.upgrade()?;
    let guard = rc.borrow();
    let entry = guard.entries.iter().find(|e| e.prefix.as_ref() == prefix && e.mount_gen == captured_gen)?;
    let (_, wiring) = entry.live.iter().rev().find(|(token, _)| token.strong_count() > 0)?;
    Some(Rc::clone(wiring))
}

#[inline(never)]
fn is_prefix_segment_focused(w: &dyn ErasedWiring, prefix: &str, tx: &Tx) -> bool {
    let Some(suffix) = tx.focused().and_then(|k| k.strip_prefix(prefix)).and_then(|r| r.strip_prefix('-')) else { return false };
    let (buf, len) = w.segments();
    buf[..usize::from(len)].iter().any(|&id| SegId(id).key_suffix() == suffix)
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

const SEG_SUFFIXES: [&str; 7] = ["year", "month", "day", "hour", "minute", "second", "period"];

#[derive(Clone, Copy, PartialEq, Eq)]
struct SegId(u8);

impl SegmentKey for SegId {
    fn key_suffix(self) -> &'static str { SEG_SUFFIXES[usize::from(self.0)] }
}

pub(super) trait FieldSegment: SegmentKey + 'static {
    fn seg_label(self) -> &'static str;
    fn seg_label_with(self, labels: &DateLabels) -> &str;
    fn to_id(self) -> u8;
    fn from_id(id: u8) -> Option<Self>;
}

impl FieldSegment for DateSegment {
    fn seg_label(self) -> &'static str { self.label() }
    fn seg_label_with(self, labels: &DateLabels) -> &str { labels.date_segment_label(self) }
    fn to_id(self) -> u8 { self as u8 }
    fn from_id(id: u8) -> Option<Self> {
        Some(match id { 0 => Self::Year, 1 => Self::Month, 2 => Self::Day, _ => return None })
    }
}
impl FieldSegment for TimeSegment {
    fn seg_label(self) -> &'static str { self.label() }
    fn seg_label_with(self, labels: &DateLabels) -> &str { labels.time_segment_label(self) }
    fn to_id(self) -> u8 { 3 + self as u8 }
    fn from_id(id: u8) -> Option<Self> {
        Some(match id {
            3 => Self::Hour, 4 => Self::Minute, 5 => Self::Second, 6 => Self::Period, _ => return None,
        })
    }
}
impl FieldSegment for DateTimeSegment {
    fn seg_label(self) -> &'static str { self.label() }
    fn seg_label_with(self, labels: &DateLabels) -> &str { labels.date_time_segment_label(self) }
    fn to_id(self) -> u8 { match self { Self::Date(d) => d.to_id(), Self::Time(t) => t.to_id() } }
    fn from_id(id: u8) -> Option<Self> {
        DateSegment::from_id(id).map(Self::Date).or_else(|| TimeSegment::from_id(id).map(Self::Time))
    }
}

fn phase_to_id<Seg: FieldSegment>(phase: SegmentEditPhase<Seg>) -> SegmentEditPhase<SegId> {
    use SegmentEditPhase as P;
    match phase {
        P::Idle => P::Idle,
        P::Focused { segment } => P::Focused { segment: SegId(segment.to_id()) },
        P::AutoAdvanced { segment } => P::AutoAdvanced { segment: SegId(segment.to_id()) },
        P::Typing { segment, buffer, digits } => P::Typing { segment: SegId(segment.to_id()), buffer, digits },
    }
}

fn phase_from_id<Seg: FieldSegment>(phase: SegmentEditPhase<SegId>) -> Option<SegmentEditPhase<Seg>> {
    use SegmentEditPhase as P;
    Some(match phase {
        P::Idle => P::Idle,
        P::Focused { segment } => P::Focused { segment: Seg::from_id(segment.0)? },
        P::AutoAdvanced { segment } => P::AutoAdvanced { segment: Seg::from_id(segment.0)? },
        P::Typing { segment, buffer, digits } => P::Typing { segment: Seg::from_id(segment.0)?, buffer, digits },
    })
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
            state, key: None, min: None, max: None, allow_empty: true,
            label: None, labels: None, description: None, invalid: false, read_only: false, disabled: false,
            lens: None, on_change: None, on_commit: None, on_paste_rejected: None, on_focus_change: None, on_key: None,
            container: None, segments_container: None, leading: None, render_segment: None,
        }
    }

    #[inline]
    pub(super) fn build_segment<B: FieldBackend<Seg = Seg>>(&self, wire: Option<&SegmentFieldWiring<B>>, seg: Seg, fmt: FormattedSegment, prefix: &str, active_seg: Option<Seg>, show_invalid: bool) -> El {
        let key = seg_key(prefix, seg.key_suffix());
        let label = self.labels.as_ref().map_or(seg.seg_label(), |l| seg.seg_label_with(l));
        let visual = self.render_segment.as_ref().map(|f| {
            f(SegmentState {
                segment: seg, key: &key, label, display: &fmt.display,
                placeholder: fmt.placeholder, active: !self.disabled && active_seg == Some(seg),
                invalid: show_invalid, read_only: self.read_only, disabled: self.disabled,
                range: fmt.range, a11y_value: &fmt.a11y_value,
            })
        });
        let decor = SegmentDecor {
            key, label, fmt, invalid: show_invalid, read_only: self.read_only, disabled: self.disabled,
        };
        finish_segment_el(visual, decor, wire.map(SegmentFieldWiring::erased), self.on_key.as_ref(), seg.to_id(), B::supports_a11y_set(seg))
    }

    #[inline]
    pub(super) fn finish_container<B: FieldBackend<State = State>>(&mut self, prefix: &str, show_invalid: bool, seg_row: El, trailing: Option<El>, wire: Option<&SegmentFieldWiring<B>>) -> El {
        let shell = ContainerShell {
            prefix, show_invalid, read_only: self.read_only, disabled: self.disabled,
            paste_slot: self.lens.is_some().then(|| B::paste_slot(&self.state)),
            container: self.container.take(), key: self.key.take(), label: self.label.as_deref(),
            description: self.description.take(), leading: self.leading.take(),
            on_focus_change: self.on_focus_change.take(),
        };
        finish_container_inner(shell, seg_row, trailing, wire.map(SegmentFieldWiring::erased))
    }
}

struct SegmentDecor<'a> {
    key: String,
    label: &'a str,
    fmt: FormattedSegment,
    invalid: bool,
    read_only: bool,
    disabled: bool,
}

#[inline(never)]
fn finish_segment_el(visual: Option<El>, decor: SegmentDecor<'_>, wire: Option<Rc<dyn ErasedWiring>>, on_key: Option<&KeyHandler>, seg_id: u8, supports_a11y_set: bool) -> El {
    let visual = visual.unwrap_or_else(|| row().child(text(decor.fmt.display).unselectable().a11y_hidden()));
    let seg_el = decorate_segment(
        visual, decor.key, decor.label, decor.fmt.a11y_value, decor.fmt.range,
        decor.invalid, decor.read_only, decor.disabled,
    );
    match (wire, on_key) {
        (Some(w), _) => bind_segment_erased(w, seg_el, seg_id, supports_a11y_set),
        (None, Some(hook)) if !decor.disabled => seg_el.on_key_handler(hook.clone()),
        _ => seg_el,
    }
}

struct ContainerShell<'a> {
    prefix: &'a str,
    show_invalid: bool,
    read_only: bool,
    disabled: bool,
    paste_slot: Option<&'a PasteSlot>,
    container: Option<El>,
    key: Option<String>,
    label: Option<&'a str>,
    description: Option<String>,
    leading: Option<El>,
    on_focus_change: Option<BoolHandler>,
}

#[inline(never)]
fn finish_container_inner(shell: ContainerShell<'_>, mut seg_row: El, trailing: Option<El>, wire: Option<Rc<dyn ErasedWiring>>) -> El {
    if let Some(slot) = shell.paste_slot {
        if !shell.disabled && !shell.read_only && let Some(w) = &wire {
            let mount_token = Rc::new(());
            let prefix = &w.meta().prefix;
            let this_gen = slot.register_live(prefix, Rc::clone(w), Rc::downgrade(&mount_token));
            let (slot_unmount, unmount_prefix) = (slot.downgrade(), Rc::clone(prefix));
            seg_row = seg_row.on_unmount_any(move |tx| {
                let _keep_alive = &mount_token;
                tx.live_only();
                unmount_paste_slot(&slot_unmount, &unmount_prefix, this_gen);
            });
        } else {
            slot.clear_prefix(shell.prefix);
        }
    }
    let mut box_el = shell
        .container.unwrap_or_else(row)
        .role("group").invalid(shell.show_invalid).disabled(shell.disabled).a11y_hit_box();
    if let Some(key) = shell.key && box_el.key_ref().is_none() { box_el = box_el.key(key); }
    if let Some(label) = shell.label { box_el = box_el.label(label.to_owned()); }
    if let Some(desc) = shell.description { box_el = box_el.description(desc); }
    box_el = box_el.children(shell.leading.into_iter().chain([seg_row]).chain(trailing));
    if let Some(w) = wire {
        bind_container_erased(w, box_el, shell.on_focus_change)
    } else if !shell.disabled && let Some(cb) = shell.on_focus_change {
        box_el.on_focus_within_change_handler(cb)
    } else {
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

fn map_action<Seg>(action: SegAction<u8>, f: fn(u8) -> Option<Seg>) -> Option<SegAction<Seg>> {
    Some(match action {
        SegAction::Commit => SegAction::Commit,
        SegAction::Step(s, d) => SegAction::Step(f(s)?, d),
        SegAction::Limit(s, m) => SegAction::Limit(f(s)?, m),
        SegAction::A11ySet(s, v) => SegAction::A11ySet(f(s)?, v),
    })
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

struct WiringMeta {
    on_key: Option<KeyHandler>,
    prefix: Rc<str>,
    read_only: bool,
    paste_slot: Weak<RefCell<LivePasteSlot>>,
}

struct WiringInner<B: FieldBackend> {
    lens: Lens<B::State>,
    on_change: Option<ValueFn<B::Value>>,
    on_commit: Option<ValueFn<B::Value>>,
    on_paste_rejected: Option<StrHandler>,
    backend: B,
    meta: WiringMeta,
}

trait ErasedWiring: 'static {
    fn meta(&self) -> &WiringMeta;
    fn first_segment_suffix(&self) -> &'static str;
    fn segments(&self) -> ([u8; 7], u8);
    fn state_id(&self, s: StateAccess<'_>) -> u64;
    fn read_phase(&self, s: StateAccess<'_>) -> SegmentEditPhase<SegId>;
    fn write_phase(&self, s: StateAccess<'_>, phase: SegmentEditPhase<SegId>);
    fn dispatch_action(&self, s: StateAccess<'_>, action: SegAction<u8>, tx: &mut Tx);
    fn clear_segment(&self, s: StateAccess<'_>, seg: u8, tx: &mut Tx);
    fn is_separator(&self, seg: u8, text: &str, auto_advanced: bool) -> bool;
    fn digit_bounds(&self, s: StateAccess<'_>, seg: u8) -> Option<(u8, u32, u32, bool)>;
    fn apply_digit(&self, s: StateAccess<'_>, seg: u8, value: u32, next: Option<u8>, tx: &mut Tx);
    fn alt_down(&self, s: StateAccess<'_>, tx: &mut Tx) -> bool;
    fn period_text(&self, s: StateAccess<'_>, seg: u8, text: &str, tx: &mut Tx) -> bool;
    fn apply_paste(&self, s: StateAccess<'_>, orig_id: u64, raw: &str, tx: &mut Tx);
}

const _: Option<&dyn ErasedWiring> = None;

fn pack_segments<Seg: FieldSegment>(segs: &[Seg]) -> ([u8; 7], u8) {
    let mut out = [0u8; 7];
    let len = segs.len().min(out.len());
    for (dst, &seg) in out[..len].iter_mut().zip(&segs[..len]) { *dst = seg.to_id(); }
    (out, len as u8)
}

impl<B: FieldBackend> ErasedWiring for WiringInner<B> {
    fn meta(&self) -> &WiringMeta { &self.meta }
    fn first_segment_suffix(&self) -> &'static str { self.backend.first_segment().key_suffix() }
    fn segments(&self) -> ([u8; 7], u8) { pack_segments(&self.backend.segments()) }
    fn state_id(&self, s: StateAccess<'_>) -> u64 { B::state_id((self.lens)(s)) }
    fn read_phase(&self, s: StateAccess<'_>) -> SegmentEditPhase<SegId> { phase_to_id(*B::phase((self.lens)(s))) }
    fn write_phase(&self, s: StateAccess<'_>, phase: SegmentEditPhase<SegId>) {
        if let Some(phase) = phase_from_id(phase) { *B::phase((self.lens)(s)) = phase; }
    }
    fn dispatch_action(&self, mut s: StateAccess<'_>, action: SegAction<u8>, tx: &mut Tx) {
        let Some(action) = map_action(action, B::Seg::from_id) else { return };
        let outcome = self.backend.run_action((self.lens)(s.reborrow()), action);
        if let Some((changed, committed)) = outcome {
            notify(s, tx, changed, committed, &self.on_change, &self.on_commit);
        }
    }
    fn clear_segment(&self, mut s: StateAccess<'_>, seg: u8, tx: &mut Tx) {
        let Some(seg) = B::Seg::from_id(seg) else { return };
        let changed = self.backend.clear_segment((self.lens)(s.reborrow()), seg);
        notify_change(s, tx, changed, &self.on_change);
    }
    fn is_separator(&self, seg: u8, text: &str, auto: bool) -> bool {
        B::Seg::from_id(seg).is_some_and(|seg| if auto { self.backend.is_auto_advanced_separator(seg, text) } else { self.backend.is_separator(seg, text) })
    }
    fn digit_bounds(&self, s: StateAccess<'_>, seg: u8) -> Option<(u8, u32, u32, bool)> { self.backend.digit_bounds((self.lens)(s), B::Seg::from_id(seg)?) }
    fn apply_digit(&self, mut s: StateAccess<'_>, seg: u8, value: u32, next: Option<u8>, tx: &mut Tx) {
        let Some(seg) = B::Seg::from_id(seg) else { return };
        let state = (self.lens)(s.reborrow());
        let changed = self.backend.apply_digit(state, seg, value);
        if let Some(next) = next.and_then(B::Seg::from_id) {
            *B::phase(state) = SegmentEditPhase::AutoAdvanced { segment: next };
        }
        notify_change(s, tx, changed, &self.on_change);
    }
    fn alt_down(&self, s: StateAccess<'_>, tx: &mut Tx) -> bool { self.backend.alt_down(s, &self.lens, self.meta.read_only, tx) }
    fn period_text(&self, mut s: StateAccess<'_>, seg: u8, text: &str, tx: &mut Tx) -> bool {
        let Some(seg) = B::Seg::from_id(seg) else { return false };
        let Some(changed) = self.backend.period_text(s.reborrow(), &self.lens, seg, text) else {
            return false;
        };
        notify_change(s, tx, changed, &self.on_change);
        true
    }
    fn apply_paste(&self, mut s: StateAccess<'_>, orig_id: u64, raw: &str, tx: &mut Tx) {
        let state = (self.lens)(s.reborrow());
        if B::state_id(state) != orig_id || !B::phase(state).is_focused() { return; }
        let pasted = self.backend.apply_paste(state, raw);
        if let Some((changed, committed)) = pasted {
            notify(s, tx, changed, committed, &self.on_change, &self.on_commit);
        } else if let Some(cb) = &self.on_paste_rejected {
            cb(s, raw, tx);
        }
    }
}

pub(super) struct SegmentFieldWiring<B: FieldBackend>(Rc<WiringInner<B>>);

impl<B: FieldBackend> SegmentFieldWiring<B> {
    pub(super) fn from_common(common: &FieldCommon<B::State, B::Value, B::Seg>, prefix: &str, backend: B) -> Option<Self> {
        let lens = Rc::clone(common.lens.as_ref().filter(|_| !common.disabled)?);
        let meta = WiringMeta {
            on_key: common.on_key.clone(), prefix: Rc::from(prefix),
            read_only: common.read_only, paste_slot: B::paste_slot(&common.state).downgrade(),
        };
        Some(Self(Rc::new(WiringInner {
            lens, on_change: common.on_change.clone(), on_commit: common.on_commit.clone(),
            on_paste_rejected: common.on_paste_rejected.clone(), backend, meta,
        })))
    }

    #[inline]
    fn erased(&self) -> Rc<dyn ErasedWiring> { Rc::clone(&self.0) as Rc<dyn ErasedWiring> }
    pub(super) fn lens(&self) -> &Lens<B::State> { &self.0.lens }
    pub(super) fn on_change(&self) -> Option<ValueFn<B::Value>> { self.0.on_change.clone() }
    pub(super) fn on_commit(&self) -> Option<ValueFn<B::Value>> { self.0.on_commit.clone() }
}

#[inline(never)]
fn bind_container_erased(w: Rc<dyn ErasedWiring>, e: El, on_focus_change: Option<BoolHandler>) -> El {
    let first_key = seg_key(&w.meta().prefix, w.first_segment_suffix());
    let wp = Rc::clone(&w);
    e.hit()
        .on_press(TxHandler::from_erased(move |s, tx| {
            let target = wp.read_phase(s).active_segment()
                .map(|seg| seg_key(&wp.meta().prefix, seg.key_suffix()))
                .unwrap_or_else(|| first_key.clone());
            tx.focus(target, false);
        }))
        .role("group")
        .on_focus_within_change_handler(BoolHandler::from_erased(move |mut s, within, tx| {
            if !within {
                let mut phase = w.read_phase(s.reborrow());
                let effects = step_segment_phase(&mut phase, SegmentEditEvent::FieldBlurred);
                w.write_phase(s.reborrow(), phase);
                if !w.meta().read_only && !effects.is_empty() {
                    w.dispatch_action(s.reborrow(), SegAction::Commit, tx);
                }
            }
            if let Some(cb) = &on_focus_change { cb.call(s, within, tx); }
        }))
}

#[inline(never)]
fn bind_segment_erased(w: Rc<dyn ErasedWiring>, mut e: El, seg: u8, supports_a11y_set: bool) -> El {
    let wf = Rc::clone(&w);
    e = e.on_focus_change_handler(BoolHandler::from_erased(move |mut s, focused, _tx| {
        let ev = if focused {
            SegmentEditEvent::SegmentFocused(SegId(seg))
        } else {
            SegmentEditEvent::SegmentBlurred(SegId(seg))
        };
        let mut phase = wf.read_phase(s.reborrow());
        apply_no_effect(&mut phase, ev);
        wf.write_phase(s, phase);
    }));

    let wk = Rc::clone(&w);
    e = e.on_key_handler(KeyHandler::from_erased(move |mut s, ev, tx| {
        let meta = wk.meta();
        if let Some(hook) = &meta.on_key && hook.call(s.reborrow(), ev, tx) { return true; }
        if is_paste_key(ev) {
            if !meta.read_only {
                let captured_gen = latest_live_gen(&meta.paste_slot, &meta.prefix);
                let orig_id = wk.state_id(s);
                if let Some(captured_gen) = captured_gen {
                    let (slot_weak, prefix) = (Weak::clone(&meta.paste_slot), Rc::clone(&meta.prefix));
                    tx.read_clipboard_erased(move |s, content, tx| {
                        // Upgrade Weak + verify prefix, mount_gen, live token & focused prefix
                        // BEFORE resolving any lens so unmounting, disabling, unwiring,
                        // cross-mirror focus moves, or cross-window rendering never apply stale paste.
                        let Some(latest) = latest_live_wiring(&slot_weak, &prefix, captured_gen) else {
                            return;
                        };
                        if latest.meta().read_only || !is_prefix_segment_focused(latest.as_ref(), &prefix, tx) {
                            return;
                        }
                        latest.apply_paste(s, orig_id, content.text(), tx);
                    });
                }
            }
            return true;
        }
        let mut ops = ErasedFieldOps { s: &mut s, w: wk.as_ref(), phase: SegmentEditPhase::Idle, phase_dirty: false };
        handle_segment_key(&mut ops, ev, tx, SegId(seg))
    }));

    if !w.meta().read_only {
        let ws = Rc::clone(&w);
        e = e.on_step_handler(StepHandler::from_erased(move |s, delta, tx| {
            ws.dispatch_action(s, SegAction::Step(seg, delta), tx);
        }));
        let wl = Rc::clone(&w);
        e = e.on_step_limit_handler(BoolHandler::from_erased(move |s, to_max, tx| {
            wl.dispatch_action(s, SegAction::Limit(seg, to_max), tx);
        }));
        if supports_a11y_set {
            e = e.on_set_value_handler(ValueHandler::from_erased(move |s, target, tx| {
                w.dispatch_action(s, SegAction::A11ySet(seg, target), tx);
            }));
        }
    }
    e
}

struct ErasedFieldOps<'a, 's> {
    s: &'a mut StateAccess<'s>,
    w: &'a dyn ErasedWiring,
    phase: SegmentEditPhase<SegId>,
    phase_dirty: bool,
}

impl ErasedFieldOps<'_, '_> {
    fn flush_phase(&mut self) {
        if self.phase_dirty {
            self.phase_dirty = false;
            self.w.write_phase(self.s.reborrow(), self.phase);
        }
    }
}

impl Drop for ErasedFieldOps<'_, '_> {
    fn drop(&mut self) { self.flush_phase(); }
}

impl SegmentOps for ErasedFieldOps<'_, '_> {
    type Seg = SegId;

    fn segments(&self) -> Vec<SegId> {
        let (buf, len) = self.w.segments();
        buf[..usize::from(len)].iter().copied().map(SegId).collect()
    }
    fn prefix(&self) -> &str { &self.w.meta().prefix }
    fn read_only(&self) -> bool { self.w.meta().read_only }
    fn phase(&mut self) -> &mut SegmentEditPhase<SegId> {
        if !self.phase_dirty {
            self.phase = self.w.read_phase(self.s.reborrow());
            self.phase_dirty = true;
        }
        &mut self.phase
    }
    fn step_segment(&mut self, seg: SegId, delta: i32, tx: &mut Tx) { self.flush_phase(); self.w.dispatch_action(self.s.reborrow(), SegAction::Step(seg.0, delta), tx); }
    fn limit_segment(&mut self, seg: SegId, to_max: bool, tx: &mut Tx) { self.flush_phase(); self.w.dispatch_action(self.s.reborrow(), SegAction::Limit(seg.0, to_max), tx); }
    fn clear_segment(&mut self, seg: SegId, tx: &mut Tx) {
        self.phase = SegmentEditPhase::Focused { segment: seg };
        self.phase_dirty = true;
        self.flush_phase();
        self.w.clear_segment(self.s.reborrow(), seg.0, tx);
    }
    fn commit(&mut self, tx: &mut Tx) { self.flush_phase(); self.w.dispatch_action(self.s.reborrow(), SegAction::Commit, tx); }
    fn is_separator(&self, seg: SegId, text: &str) -> bool { self.w.is_separator(seg.0, text, false) }
    fn is_auto_advanced_separator(&self, seg: SegId, text: &str) -> bool { self.w.is_separator(seg.0, text, true) }
    fn digit_bounds(&mut self, seg: SegId) -> Option<(u8, u32, u32, bool)> { self.flush_phase(); self.w.digit_bounds(self.s.reborrow(), seg.0) }
    fn apply_digit(&mut self, seg: SegId, value: u32, advance: bool, tx: &mut Tx) {
        self.flush_phase();
        let next = advance.then(|| neighbor(&self.segments(), seg, 1)).flatten();
        self.w.apply_digit(self.s.reborrow(), seg.0, value, next.map(|n| n.0), tx);
        if let Some(next) = next { tx.focus(seg_key(self.prefix(), next.key_suffix()), true); }
    }
    fn alt_down(&mut self, tx: &mut Tx) -> bool { self.flush_phase(); self.w.alt_down(self.s.reborrow(), tx) }
    fn period_text(&mut self, seg: SegId, text: &str, tx: &mut Tx) -> bool { self.flush_phase(); self.w.period_text(self.s.reborrow(), seg.0, text, tx) }
}
