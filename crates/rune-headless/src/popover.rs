//! Headless anchored [`Popover`] primitive: pairs a caller-supplied trigger [`El`] with a
//! caller-supplied floating surface [`El`], ARIA popup attributes, floating placement, focus
//! return, and optional outside-press / Escape dismissal without any default visual chrome.

use rune::{El, HasPopup, Transition, TxHandler, row};

use super::dismiss::Dismiss;
use super::floating::FloatingPlacement;
use crate::{Placement, content_key, scrim_key, trigger_key};

/// Generates uniform builder setters, getters, and collection push/extend methods grouped by kind.
macro_rules! builder_setters {
    (@fn $m:ident, $f:ident, $ty:ty, $v:ident => $rhs:expr) => {
        #[doc = concat!("Sets `", stringify!($m), "`.")]
        pub fn $m(mut self, $v: $ty) -> Self { self.$f = $rhs; self }
    };
    (@g (set($ty:ty): $($f:ident),+)) => { $( $crate::popover::builder_setters!(@fn $f, $f, $ty, v => v); )+ };
    (@g (set: $($m:ident => $f:ident : $ty:ty),+)) => { $( $crate::popover::builder_setters!(@fn $m, $f, $ty, v => v); )+ };
    (@g (some($ty:ty): $($f:ident),+)) => { $( $crate::popover::builder_setters!(@fn $f, $f, $ty, v => Some(v)); )+ };
    (@g (some: $($m:ident => $f:ident : $ty:ty),+)) => { $( $crate::popover::builder_setters!(@fn $m, $f, $ty, v => Some(v)); )+ };
    (@g (into($ty:ty): $($f:ident),+)) => { $( $crate::popover::builder_setters!(@fn $f, $f, impl Into<$ty>, v => v.into()); )+ };
    (@g (some_into($ty:ty): $($f:ident),+)) => { $( $crate::popover::builder_setters!(@fn $f, $f, impl Into<$ty>, v => Some(v.into())); )+ };
    (@g (nonblank: $($f:ident),+)) => { $( $crate::popover::builder_setters!(@fn $f, $f, impl Into<String>, v => $crate::nonblank(v)); )+ };
    (@g (opt_str: $($f:ident),+)) => { $( $crate::popover::builder_setters!(@fn $f, $f, Option<&str>, v => v.map(str::to_owned)); )+ };
    (@g (boxed: $($f:ident : $ty:ty),+)) => { $( $crate::popover::builder_setters!(@fn $f, $f, $ty, v => Some(Box::new(v))); )+ };
    (@g (rc: $($f:ident : $ty:ty),+)) => { $( $crate::popover::builder_setters!(@fn $f, $f, $ty, v => Some(std::rc::Rc::new(v))); )+ };
    (@g (push: $one:ident, $many:ident => $f:ident : $ty:ty)) => {
        #[doc = concat!("Appends one item to `", stringify!($f), "`.")]
        pub fn $one(mut self, item: $ty) -> Self { self.$f.push(item); self }
        #[doc = concat!("Appends multiple items to `", stringify!($f), "`.")]
        pub fn $many(mut self, items: impl IntoIterator<Item = $ty>) -> Self { self.$f.extend(items); self }
    };
    (@g (push_into: $one:ident, $many:ident => $f:ident : $ty:ty)) => {
        #[doc = concat!("Appends one item to `", stringify!($f), "`.")]
        pub fn $one(mut self, item: impl Into<$ty>) -> Self { self.$f.push(item.into()); self }
        #[doc = concat!("Appends multiple items to `", stringify!($f), "`.")]
        pub fn $many(mut self, items: impl IntoIterator<Item = impl Into<$ty>>) -> Self { self.$f.extend(items.into_iter().map(Into::into)); self }
    };
    (@g (get_str: $($m:ident => $f:ident),+)) => {
        $( #[doc = concat!("Returns `", stringify!($f), "`.")] pub fn $m(&self) -> &str { &self.$f } )+
    };
    (@g (get_opt_str: $($m:ident => $f:ident),+)) => {
        $( #[doc = concat!("Returns `", stringify!($f), "`.")] pub fn $m(&self) -> Option<&str> { self.$f.as_deref() } )+
    };
    (@g (get_copy($ty:ty): $($m:ident => $f:ident),+)) => {
        $( #[doc = concat!("Returns `", stringify!($f), "`.")] pub fn $m(&self) -> $ty { self.$f } )+
    };
    ($( $group:tt )*) => { $( $crate::popover::builder_setters!(@g $group); )* };
}
pub(crate) use builder_setters;

/// Generates shared floating anchor, placement, and surface setters across overlay builders.
macro_rules! floating_builder_setters {
    (placement: $($field:ident).+) => {
        /// Preferred placement relative to the trigger (preserves the configured gap, margin,
        /// boundary, and scope).
        pub fn placement(mut self, placement: $crate::Placement) -> Self {
            self.$($field).+ = self.$($field).+.set_placement(placement);
            self
        }
        /// Minimum inset in points from viewport/boundary edges (default `8.0`).
        pub fn margin(mut self, margin: f32) -> Self {
            self.$($field).+ = self.$($field).+.margin(margin);
            self
        }
        /// Confines the floating surface to the element keyed `key` (intersected with the window)
        /// via [`FloatingPlacement::boundary`](crate::FloatingPlacement::boundary) and
        /// [`El::anchored_in`](rune::El::anchored_in). Passing an empty string clears any
        /// previously configured boundary and returns to clamping against the full window.
        pub fn boundary(mut self, key: impl Into<String>) -> Self {
            self.$($field).+ = self.$($field).+.boundary(key);
            self
        }
        /// Associates explicit-rect floating surfaces with the element keyed `key` via
        /// [`FloatingPlacement::scope`](crate::FloatingPlacement::scope) and
        /// [`El::anchored_scope`](rune::El::anchored_scope) for modal focus/hit scoping and
        /// stacking order. Passing an empty string clears any previously configured scope.
        pub fn scope(mut self, key: impl Into<String>) -> Self {
            self.$($field).+ = self.$($field).+.scope(key);
            self
        }
        /// Full [`FloatingPlacement`](crate::FloatingPlacement) configuration.
        pub fn floating(mut self, floating: $crate::FloatingPlacement) -> Self { self.$($field).+ = floating; self }
    };
    (placement_with_gap: $($field:ident).+) => {
        $crate::popover::floating_builder_setters!(placement: $($field).+);
        /// Distance in points between trigger and floating surface (default `4.0`).
        pub fn gap(mut self, gap: f32) -> Self { self.$($field).+ = self.$($field).+.gap(gap); self }
    };
    (trigger: $($field:ident).+) => {
        /// Sets the custom trigger element rendered in place.
        pub fn trigger(mut self, trigger: rune::El) -> Self { self.$($field).+ = Some(trigger); self }
    };
    (surface: $($prefix:ident.)*) => {
        $crate::popover::floating_builder_setters!(trigger: $($prefix.)*trigger);
        /// Sets the custom surface element mounted into `layer` while open.
        pub fn content(mut self, content: rune::El) -> Self { self.$($prefix.)*content = Some(content); self }
        /// Sets the custom surface element lazily, invoking `render` only when `open` is true.
        pub fn content_with(mut self, render: impl FnOnce() -> rune::El) -> Self {
            if self.$($prefix.)*open { self.$($prefix.)*content = Some(render()); }
            self
        }
        /// Controls whether the floating surface is mounted.
        pub fn open(mut self, open: bool) -> Self { self.$($prefix.)*open = open; self }
        $crate::popover::floating_builder_setters!(placement_with_gap: $($prefix.)*floating);
    };
    (trigger_floating: $($prefix:ident.)*) => {
        $crate::popover::floating_builder_setters!(trigger: $($prefix.)*trigger);
        $crate::popover::floating_builder_setters!(placement_with_gap: $($prefix.)*floating);
    };
}
pub(crate) use floating_builder_setters;

/// Generates typed `on_X` and `on_X_tx` pairs forwarding to an erased `TxHandler` setter.
macro_rules! tx_handler_setters {
    ($on:ident, $on_tx:ident, $on_handler:ident, $doc:literal) => {
        #[doc = $doc]
        pub fn $on<S: 'static>(self, f: impl Fn(&mut S) + 'static) -> Self {
            self.$on_handler(rune::TxHandler::new(move |s: &mut S, _: &mut rune::Tx| {
                f(s)
            }))
        }
        #[doc = concat!("[`Self::", stringify!($on), "`] receiving [`Tx`](rune::Tx).")]
        pub fn $on_tx<S: 'static>(self, f: impl Fn(&mut S, &mut rune::Tx) + 'static) -> Self {
            self.$on_handler(rune::TxHandler::new(f))
        }
    };
}
pub(crate) use tx_handler_setters;

/// Generates `(on_X, on_X_tx)` typed callback pairs forwarding to an erased `Rc` handler setter.
macro_rules! handler_pair_setters {
    (@wrap cast $S:ident, $self:ident, $on_handler:ident, $f:ident, ($($arg:ident),+)) => {
        $self.$on_handler(std::rc::Rc::new(move |s, $($arg),+, tx| { if let Some(s) = s.cast::<$S>() { $f(s, $($arg),+, tx); } }))
    };
    (@wrap downcast $S:ident, $self:ident, $on_handler:ident, $f:ident, ($($arg:ident),+)) => {
        $self.$on_handler(std::rc::Rc::new(move |s, $($arg),+, tx| $f(s.downcast::<$S>(), $($arg),+, tx)))
    };
    ($mode:ident : $( $on:ident, $on_tx:ident => $on_handler:ident ($($arg:ident : $ty:ty),+); )+) => {
        $(
            #[doc = concat!("Registers a typed `", stringify!($on), "` callback.")]
            pub fn $on<S: 'static>(self, f: impl Fn(&mut S, $($ty),+) + 'static) -> Self {
                self.$on_tx(move |s: &mut S, $($arg),+, _: &mut rune::Tx| f(s, $($arg),+))
            }
            #[doc = concat!("[`Self::", stringify!($on), "`] receiving [`Tx`](rune::Tx).")]
            pub fn $on_tx<S: 'static>(self, f: impl Fn(&mut S, $($ty),+, &mut rune::Tx) + 'static) -> Self {
                $crate::popover::handler_pair_setters!(@wrap $mode S, self, $on_handler, f, ($($arg),+))
            }
        )+
    };
}
pub(crate) use handler_pair_setters;

/// Applies optional builder/element methods (`if let Some(v) = expr { target = target.method(v); }`).
macro_rules! apply_opt {
    ($target:ident; $( $val:expr => $method:ident ),+ $(,)?) => {
        $( if let Some(v) = $val { $target = $target.$method(v); } )+
    };
}
pub(crate) use apply_opt;

/// Generates 1-for-1 builder forwarding methods onto an inner builder field (`self.$field`).
macro_rules! delegate_builder_methods {
    (@m $field:tt, $target:literal, $method:ident $(< $gen:ident : $bound:lifetime >)? ($($arg:ident : $ty:ty),*)) => {
        #[doc = concat!("Delegates to [`", $target, "::", stringify!($method), "`].")]
        pub fn $method $(< $gen : $bound >)? (mut self, $($arg : $ty),*) -> Self { self.$field = self.$field.$method($($arg),*); self }
    };
    (@e $field:tt, $target:literal, (($ty:ty): $($method:ident),+)) => {
        $( $crate::popover::delegate_builder_methods!(@m $field, $target, $method(v: $ty)); )+
    };
    (@e $field:tt, $target:literal, ($method:ident $(< $gen:ident : $bound:lifetime >)? ($($arg:ident : $ty:ty),*))) => {
        $crate::popover::delegate_builder_methods!(@m $field, $target, $method $(< $gen : $bound >)? ($($arg : $ty),*));
    };
    (@e $field:tt, $target:literal, ($method:ident ($($arg:ident : $ty:ty),*) -> $ret:ty)) => {
        #[doc = concat!("Delegates to [`", $target, "::", stringify!($method), "`].")]
        pub fn $method(self, $($arg : $ty),*) -> $ret { self.$field.$method($($arg),*) }
    };
    ($field:tt => $target:literal; $( $entry:tt )*) => {
        $( $crate::popover::delegate_builder_methods!(@e $field, $target, $entry); )*
    };
}
pub(crate) use delegate_builder_methods;

/// Resolves the anchor key and returned trigger element for [`Popover`] and [`crate::Menu`].
///
/// When `wrap_trigger` is `false` and `trigger` is `Some`, anchoring attaches directly to the
/// trigger element (preserving its existing non-empty key, or stamping `{key}-trigger`) without an
/// extra `row()` wrapper.
pub(crate) fn resolve_trigger_anchor(
    key: &str,
    wrap_trigger: bool,
    trigger: Option<El>,
) -> (String, El) {
    match (wrap_trigger, trigger) {
        (false, Some(t)) => match t.key_ref().filter(|k| !k.is_empty()).map(str::to_owned) {
            Some(existing) => (existing, t),
            None => {
                let k = trigger_key(key);
                let t = t.key(k.clone());
                (k, t)
            }
        },
        (_, trigger) => {
            let k = trigger_key(key);
            let anchor = row().key(k.clone()).children(trigger);
            (k, anchor)
        }
    }
}

/// Headless anchored popover builder.
///
/// Renders the trigger in place (wrapped in a keyed anchor with `aria-expanded`, `aria-haspopup`,
/// and `aria-controls`) and, while `open` is true, pushes the caller's unstyled content surface
/// (plus any dismiss scrim) into `layer` for mounting with [`crate::root`].
pub struct Popover {
    key: String,
    trigger: Option<El>,
    content: Option<El>,
    open: bool,
    floating: FloatingPlacement,
    role: &'static str,
    has_popup: Option<HasPopup>,
    controls: bool,
    label: Option<String>,
    description: Option<String>,
    modal: bool,
    modal_wheel_outside: bool,
    modal_wheel_through: bool,
    focus_return: bool,
    wrap_trigger: bool,
    dismiss: Option<Dismiss>,
    on_close: Option<TxHandler>,
    transition: Option<Transition>,
    wrap_anchored: Option<Box<dyn FnOnce(El) -> El>>,
}

impl Popover {
    /// Creates a headless popover keyed `key` (closed by default, modal dismissal, `BottomStart`
    /// placement, `role="dialog"`, `aria-haspopup="dialog"`).
    #[inline]
    pub fn new(key: impl Into<String>) -> Self {
        Self::new_inner(key.into())
    }

    fn new_inner(key: String) -> Self {
        Self {
            key,
            trigger: None,
            content: None,
            open: false,
            floating: FloatingPlacement::new(Placement::BottomStart),
            role: "dialog",
            has_popup: Some(HasPopup::Dialog),
            controls: true,
            label: None,
            description: None,
            modal: true,
            modal_wheel_outside: false,
            modal_wheel_through: false,
            focus_return: true,
            wrap_trigger: true,
            dismiss: None,
            on_close: None,
            transition: None,
            wrap_anchored: None,
        }
    }

    floating_builder_setters!(surface:);
    builder_setters!(
        (set: role => role: &'static str, has_popup => has_popup: Option<HasPopup>)
        (set(bool): controls, modal, focus_return)
        (nonblank: label)
        (some_into(String): description)
    );

    /// Dismisses the popover on a non-momentum wheel outside it and forwards that wheel beneath.
    /// Enabling this clears [`Self::modal_wheel_through`].
    pub fn modal_wheel_outside(mut self, enabled: bool) -> Self {
        self.modal_wheel_outside = enabled;
        if enabled { self.modal_wheel_through = false; }
        self
    }

    /// Lets a wheel or trackpad scroll (including momentum) outside the popover scroll what lies
    /// beneath while keeping the popover open. Enabling this clears [`Self::modal_wheel_outside`].
    pub fn modal_wheel_through(mut self, enabled: bool) -> Self {
        self.modal_wheel_through = enabled;
        if enabled { self.modal_wheel_outside = false; }
        self
    }

    /// Whether [`Self::build`] wraps the trigger in a keyed `row()` anchor (`true` by default).
    ///
    /// When `false`, anchoring and ARIA popup attributes attach directly to the caller's trigger
    /// element so layout modifiers chained onto the returned [`El`] (such as `w_full()`) apply to
    /// the trigger itself. A non-empty key already on the trigger is preserved and used as the
    /// anchor; otherwise `{key}-trigger` is stamped onto it.
    pub fn wrap_trigger(mut self, wrap: bool) -> Self {
        self.wrap_trigger = wrap;
        self
    }

    /// Supplies a custom [`Dismiss`] strategy directly.
    pub fn dismiss(mut self, dismiss: Dismiss) -> Self {
        self.dismiss = Some(dismiss);
        self.on_close = None;
        self
    }

    tx_handler_setters!(
        on_close,
        on_close_tx,
        on_close_handler,
        "Registers a close callback for outside presses and Escape."
    );

    /// Installs a pre-erased [`TxHandler`] for outside presses and Escape.
    pub fn on_close_handler(mut self, handler: TxHandler) -> Self {
        self.dismiss = None;
        self.on_close = Some(handler);
        self
    }

    /// Sets an enter/exit [`Transition`] on the anchored floating surface (applied before
    /// [`Self::wrap_anchored`]).
    pub fn transition(mut self, transition: Transition) -> Self {
        self.transition = Some(transition);
        self
    }

    /// Transforms the anchored floating surface after [`FloatingPlacement::apply`] and
    /// [`Self::transition`] before pushing it into `layer`.
    pub fn wrap_anchored(mut self, wrap: impl FnOnce(El) -> El + 'static) -> Self {
        self.wrap_anchored = Some(Box::new(wrap));
        self
    }

    pub(crate) fn wrap_anchored_boxed(mut self, wrap: Box<dyn FnOnce(El) -> El>) -> Self {
        self.wrap_anchored = Some(wrap);
        self
    }

    /// Returns the keyed trigger wrapper and, when open, pushes the anchored floating surface (and
    /// any dismiss scrim) into `layer`.
    pub fn build(self, layer: &mut Vec<El>) -> El {
        let panel_key = content_key(&self.key);
        let open = self.open;
        let has_popup = self.has_popup;

        let controls = self.controls;
        let trigger = self.trigger.map(|mut t| {
            t = t.expanded(open);
            apply_opt!(t; has_popup => has_popup);
            if open && controls {
                t = t.controls(panel_key.clone());
            }
            t
        });
        let (anchor_key, anchor) = resolve_trigger_anchor(&self.key, self.wrap_trigger, trigger);
        if !open {
            return anchor;
        }

        let mut surface = self
            .content
            .unwrap_or_else(rune::el)
            .key(panel_key)
            .role(self.role);
        apply_opt!(surface; self.label => label, self.description => description);
        if self.focus_return {
            surface = surface.focus_return(&anchor_key);
        }

        let dismiss = self.dismiss.or_else(|| {
            let sk = scrim_key(&self.key);
            let modal = self.modal;
            self.on_close.map(|handler| {
                if modal {
                    Dismiss::modal_handler(sk, handler)
                } else {
                    Dismiss::non_modal_handler(sk, handler)
                }
            })
        });
        if let Some(mut d) = dismiss {
            if self.modal_wheel_through {
                d = d.modal_wheel_through(true);
            } else if self.modal_wheel_outside {
                d = d.modal_wheel_outside(true);
            }
            if let Some(t) = self.transition {
                fn scrim_transition_for(t: Transition) -> Transition {
                    if t.springs == rune::SpringPair::NONE {
                        Transition::none()
                    } else {
                        Transition::opacity().springs(t.springs)
                    }
                }
                d = d.transition_if_unset(scrim_transition_for(t));
            }
            surface = d.mount_anchored(surface, &anchor_key, layer);
        }

        let mut anchored = self.floating.apply(surface, &anchor_key);
        apply_opt!(anchored; self.transition => transition);
        if let Some(wrap) = self.wrap_anchored {
            anchored = wrap(anchored);
        }
        layer.push(anchored);
        anchor
    }
}
