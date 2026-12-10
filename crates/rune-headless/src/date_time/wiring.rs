//! Shared builder state, event wiring, and keyboard handlers for headless
//! [`TimeField`](super::TimeField), [`DateField`](super::DateField), and
//! [`DateTimeField`](super::DateTimeField).

use std::rc::Rc;

use rune::{
    BoolHandler, El, KeyHandler, StateAccess, StepHandler, Tx, TxHandler, ValueHandler, row, text,
};

use super::bind::{ValueFn, notify, notify_change};
use super::keys::{SegmentKey, SegmentOps, handle_segment_key};
use super::machine::{
    Change, DateSegment, DateTimeSegment, FormattedSegment, SegmentEditEvent, SegmentEditPhase,
    SegmentState, TimeSegment, apply_no_effect, decorate_segment, seg_key, step_segment_phase,
};
use crate::Lens;

pub(super) type RenderSegmentFn<Seg> = Box<dyn Fn(SegmentState<'_, Seg>) -> El>;

pub(super) trait FieldSegment: SegmentKey + 'static {
    fn seg_label(self) -> &'static str;
}

macro_rules! impl_field_segment {
    ($($T:ty),+ $(,)?) => {
        $(impl FieldSegment for $T { fn seg_label(self) -> &'static str { <$T>::label(self) } })+
    };
}

impl_field_segment!(DateSegment, TimeSegment, DateTimeSegment);

pub(super) struct FieldCommon<State, Value, Seg: Copy + Eq> {
    pub(super) state: State,
    pub(super) key: Option<String>,
    pub(super) min: Option<Value>,
    pub(super) max: Option<Value>,
    pub(super) allow_empty: bool,
    pub(super) label: Option<String>,
    pub(super) description: Option<String>,
    pub(super) invalid: bool,
    pub(super) read_only: bool,
    pub(super) disabled: bool,
    pub(super) lens: Option<Lens<State>>,
    pub(super) on_change: Option<ValueFn<Value>>,
    pub(super) on_commit: Option<ValueFn<Value>>,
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
            description: None,
            invalid: false,
            read_only: false,
            disabled: false,
            lens: None,
            on_change: None,
            on_commit: None,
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
        let label = seg.seg_label();
        let visual = match &self.render_segment {
            Some(f) => f(SegmentState {
                segment: seg,
                key: &key,
                label,
                display: &fmt.display,
                placeholder: fmt.placeholder,
                active,
                invalid: show_invalid,
                read_only: self.read_only,
                disabled: self.disabled,
                range: fmt.range,
                a11y_value: &fmt.a11y_value,
            }),
            None => row().child(text(fmt.display).unselectable().a11y_hidden()),
        };
        let seg_el = decorate_segment(
            visual,
            key,
            label,
            fmt.a11y_value,
            fmt.range,
            show_invalid,
            self.read_only,
            self.disabled,
        );
        if let Some(w) = wire {
            w.bind_segment(seg_el, seg)
        } else if !self.disabled
            && let Some(hook) = &self.on_key
        {
            seg_el.on_key_handler(hook.clone())
        } else {
            seg_el
        }
    }

    pub(super) fn finish_container<B: FieldBackend>(
        &mut self,
        show_invalid: bool,
        seg_row: El,
        trailing: Option<El>,
        wire: Option<&SegmentFieldWiring<B>>,
    ) -> El {
        let mut box_el = self
            .container
            .take()
            .unwrap_or_else(row)
            .role("group")
            .invalid(show_invalid)
            .disabled(self.disabled);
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
        if let Some(leading) = self.leading.take() {
            box_el = box_el.child(leading);
        }
        box_el = box_el.child(seg_row);
        if let Some(trailing) = trailing {
            box_el = box_el.child(trailing);
        }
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
        pub fn range(mut self, range: std::ops::RangeInclusive<$Value>) -> Self {
            self.common.min = Some(*range.start());
            self.common.max = Some(*range.end());
            self
        }
        /// Whether clearing a segment produces `None` (default `true`).
        pub fn allow_empty(mut self, allow: bool) -> Self { self.common.allow_empty = allow; self }
        /// Accessible name for the `role="group"` container.
        pub fn label(mut self, label: impl Into<String>) -> Self { self.common.label = $crate::nonblank(label); self }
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
        pub fn render_segment(mut self, render: impl Fn($crate::date_time::SegmentState<'_, $Seg>) -> rune::El + 'static) -> Self {
            self.common.render_segment = Some(Box::new(render));
            self
        }
    };
}

macro_rules! impl_common_backend_ops {
    ($State:ty, $Value:ty, $Seg:ty) => {
        type State = $State;
        type Value = $Value;
        type Seg = $Seg;

        fn phase(state: &mut $State) -> &mut $crate::date_time::SegmentEditPhase<$Seg> {
            &mut state.phase
        }
        fn run_action(
            &self,
            state: &mut $State,
            action: $crate::date_time::wiring::SegAction<$Seg>,
        ) -> Option<($crate::date_time::machine::Change<$Value>, Option<$Value>)> {
            match action {
                $crate::date_time::wiring::SegAction::Commit => Some(state.commit(&self.spec)),
                $crate::date_time::wiring::SegAction::Step(seg, d) => {
                    Some(state.apply_step_and_clamp(seg, d, &self.spec))
                }
                $crate::date_time::wiring::SegAction::Limit(seg, to_max) => {
                    Some(state.apply_limit_and_clamp(seg, to_max, &self.spec))
                }
                $crate::date_time::wiring::SegAction::A11ySet(seg, target) => {
                    state.apply_a11y_set(seg, target, &self.spec)
                }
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

    fn phase(state: &mut Self::State) -> &mut SegmentEditPhase<Self::Seg>;
    fn first_segment(&self) -> Self::Seg;
    fn segments(&self) -> Vec<Self::Seg>;
    fn supports_a11y_set(_seg: Self::Seg) -> bool {
        true
    }
    fn run_action(
        &self,
        state: &mut Self::State,
        action: SegAction<Self::Seg>,
    ) -> Option<(Change<Self::Value>, Option<Self::Value>)>;
    fn clear_segment(&self, state: &mut Self::State, seg: Self::Seg) -> Change<Self::Value>;
    fn apply_digit(
        &self,
        state: &mut Self::State,
        seg: Self::Seg,
        value: u32,
    ) -> Change<Self::Value>;
    fn is_separator(&self, seg: Self::Seg, text: &str) -> bool;
    fn digit_bounds(&self, state: &Self::State, seg: Self::Seg) -> Option<(u8, u32, u32, bool)>;
    fn alt_down(
        &self,
        _s: StateAccess<'_>,
        _lens: &Lens<Self::State>,
        _read_only: bool,
        _tx: &mut Tx,
    ) -> bool {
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
}

struct WiringInner<B: FieldBackend> {
    lens: Lens<B::State>,
    on_change: Option<ValueFn<B::Value>>,
    on_commit: Option<ValueFn<B::Value>>,
    on_key: Option<KeyHandler>,
    backend: B,
    prefix: Rc<str>,
    read_only: bool,
}

impl<B: FieldBackend> WiringInner<B> {
    fn dispatch_action(&self, mut s: StateAccess<'_>, action: SegAction<B::Seg>, tx: &mut Tx) {
        if let Some((changed, committed)) =
            self.backend.run_action((self.lens)(s.reborrow()), action)
        {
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
        if common.disabled {
            return None;
        }
        let lens = Rc::clone(common.lens.as_ref()?);
        Some(Self(Rc::new(WiringInner {
            lens,
            on_change: common.on_change.clone(),
            on_commit: common.on_commit.clone(),
            on_key: common.on_key.clone(),
            backend,
            prefix: Rc::from(prefix),
            read_only: common.read_only,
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
                let effects = step_segment_phase(
                    B::phase((w.lens)(s.reborrow())),
                    SegmentEditEvent::FieldBlurred,
                );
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
    fn digit_bounds(&mut self, seg: B::Seg) -> Option<(u8, u32, u32, bool)> {
        let state = (self.w.lens)(self.s.reborrow());
        self.w.backend.digit_bounds(state, seg)
    }
    fn apply_digit(&mut self, seg: B::Seg, value: u32, advance: bool, tx: &mut Tx) {
        let changed = self
            .w
            .backend
            .apply_digit((self.w.lens)(self.s.reborrow()), seg, value);
        notify_change(self.s.reborrow(), tx, changed, &self.w.on_change);
        if advance {
            self.focus_neighbor(seg, 1, tx);
        }
    }
    fn alt_down(&mut self, tx: &mut Tx) -> bool {
        self.w
            .backend
            .alt_down(self.s.reborrow(), &self.w.lens, self.w.read_only, tx)
    }
    fn period_text(&mut self, seg: B::Seg, text: &str, tx: &mut Tx) -> bool {
        let Some(changed) = self
            .w
            .backend
            .period_text(self.s.reborrow(), &self.w.lens, seg, text)
        else {
            return false;
        };
        notify_change(self.s.reborrow(), tx, changed, &self.w.on_change);
        true
    }
}
