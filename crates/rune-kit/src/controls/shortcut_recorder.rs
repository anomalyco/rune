//! A physical shortcut editor. The app owns registration and can reject a proposed change.

use std::rc::Rc;

use rune::{El, Shortcut, ShortcutError, Tx, col, row, text};
use rune_headless::shortcut::{
    DEFAULT_PLACEHOLDER, DEFAULT_RECORDING_PLACEHOLDER, ShortcutAccess, ShortcutChange,
};
pub use rune_headless::{
    ShortcutRecorderState, ShortcutRejection, shortcut_error_message, shortcut_rejection_message,
};

use crate::{Keybind, Kit, headless};

type Message = Box<dyn Fn(&ShortcutError, Option<&Shortcut>) -> String>;

/// Click (or activate with Enter/Space) to record. Escape cancels; Backspace clears.
/// `on_change` must register the proposed binding before releasing the previous registration:
/// returning an error keeps the old value and shows the refused chord with a message
/// (`error_message` words it). An unchanged chord is a no-op unless the state was marked
/// unregistered (`ShortcutRecorderState::mark_unregistered`). A chord without ⌘, ⌃ or ⌥ (Ctrl,
/// Alt or Super elsewhere) other than F1–F24 or Print Screen is refused before `on_change` unless
/// `allow_unmodified`.
pub struct ShortcutRecorder<S> {
    key: String,
    state: ShortcutRecorderState,
    message: Message,
    width: f32,
    disabled: bool,
    unmodified: bool,
    label: Option<String>,
    access: ShortcutAccess<S>,
    change: Option<ShortcutChange<S>>,
}

impl<S: 'static> ShortcutRecorder<S> {
    pub fn new(
        key: impl Into<String>,
        state: &ShortcutRecorderState,
        access: impl for<'a> Fn(&'a mut S) -> &'a mut ShortcutRecorderState + 'static,
    ) -> Self {
        Self {
            key: key.into(),
            state: state.clone(),
            message: Box::new(shortcut_error_message),
            width: 240.0,
            disabled: false,
            unmodified: false,
            label: None,
            access: Rc::new(access),
            change: None,
        }
    }

    /// The accessible name: what the shortcut does ("Show window"). Assistive technology then
    /// reads the recorded keys as its value. Without it the keys (or "Record shortcut") name it.
    pub fn label(mut self, l: impl Into<String>) -> Self {
        self.label = Some(l.into());
        self
    }

    pub fn on_change(
        mut self,
        change: impl Fn(&mut S, Option<&Shortcut>, &mut Tx) -> Result<(), ShortcutError> + 'static,
    ) -> Self {
        self.change = Some(Rc::new(change));
        self
    }

    /// Words the error shown under the recorder, given the refused chord (None when clearing
    /// was refused). The default, `shortcut_error_message`, is sentence-case and names the
    /// chord: "⌃J is already in use."
    pub fn error_message(
        mut self,
        message: impl Fn(&ShortcutError, Option<&Shortcut>) -> String + 'static,
    ) -> Self {
        self.message = Box::new(message);
        self
    }

    /// Propose chords without a modifier too, such as Space or ⇧A. Registering one globally
    /// also needs `App::allow_unmodified_shortcuts`.
    pub fn allow_unmodified(mut self) -> Self {
        self.unmodified = true;
        self
    }

    pub fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn build(self, k: &Kit) -> El {
        let visual = build_control_visual(k, &self.state, self.width);
        let control = headless::ShortcutRecorder::from_rc(&self.key, &self.state, visual, self.access)
            .label_opt(self.label)
            .disabled(self.disabled)
            .allow_unmodified(self.unmodified)
            .on_change_rc(self.change)
            .build();
        wrap_field(k, &self.key, self.width, &self.state, self.message, control)
    }
}

fn build_control_visual(k: &Kit, state: &ShortcutRecorderState, width: f32) -> El {
    let labels = state.keycaps();
    let placeholder = if state.is_recording() { DEFAULT_RECORDING_PLACEHOLDER } else { DEFAULT_PLACEHOLDER };
    let border = if state.rejection().is_some() {
        k.c.danger.border
    } else if state.is_recording() {
        k.c.border_focus
    } else {
        k.c.border_base
    };
    let inner = if labels.is_empty() {
        text(placeholder).font(k.ty.ui_compact).color(k.field_placeholder_color())
    } else {
        Keybind::new(&labels).build(k)
    };
    k.focus_ring(
        row()
            .w(width)
            .h(k.text_size(32.0))
            .px(8.0)
            .center_y()
            .radius(k.radius.md)
            .fill(k.c.bg_base)
            .border(1.0, border)
            .child(inner.a11y_hidden()),
        2.0,
        2.0,
    )
}

fn wrap_field(
    k: &Kit,
    key: &str,
    width: f32,
    state: &ShortcutRecorderState,
    message: Message,
    control: El,
) -> El {
    let mut root = col().key(format!("{key}-field")).w(width).gap(4.0).child(control);
    if let Some(rejection) = state.rejection() {
        let copy = match rejection {
            ShortcutRejection::Error(error) => message(error, state.refused()),
            ShortcutRejection::Message(_) => shortcut_rejection_message(rejection, state.refused()),
        };
        let err = text(copy)
            .font(k.ty.small_medium)
            .color(k.c.danger.fg)
            .wrap()
            .w_full();
        root = root.child(headless::ShortcutRecorder::<()>::error_alert(err));
    }
    root
}