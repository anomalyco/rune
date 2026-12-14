// Important: all XIM calls need to happen from the same thread!

mod callbacks;
mod context;
mod inner;
mod input_method;

use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

use self::callbacks::*;
use self::context::ImeContext;
pub use self::context::ImeContextCreationError;
use self::inner::{close_im, ImeInner};
use self::input_method::PotentialInputMethods;
use super::{ffi, util, XConnection, XError};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum ImeEvent {
    Enabled,
    Start,
    Update(String, usize),
    End,
    Disabled,
}

pub type ImeReceiver = Receiver<ImeRequest>;
pub type ImeSender = Sender<ImeRequest>;
pub type ImeEventReceiver = Receiver<(ffi::Window, ImeEvent)>;
pub type ImeEventSender = Sender<(ffi::Window, ImeEvent)>;

/// Request to control XIM handler from the window.
pub enum ImeRequest {
    /// Set IME spot position for given `window_id`.
    Position(ffi::Window, i16, i16),

    /// Allow IME input for the given `window_id`.
    Allow(ffi::Window, bool),
}

#[derive(Debug)]
pub(crate) enum ImeCreationError {
    // Boxed to prevent large error type
    OpenFailure(Box<PotentialInputMethods>),
    SetDestroyCallbackFailed(#[allow(dead_code)] XError),
}

pub(crate) struct Ime {
    xconn: Arc<XConnection>,
    // The actual meat of this struct is boxed away, since it needs to have a fixed location in
    // memory so we can pass a pointer to it around.
    inner: Box<ImeInner>,
}

impl Ime {
    pub fn new(
        xconn: Arc<XConnection>,
        event_sender: ImeEventSender,
    ) -> Result<Self, ImeCreationError> {
        let potential_input_methods = PotentialInputMethods::new(&xconn);

        let (mut inner, client_data) = {
            let mut inner = Box::new(ImeInner::new(xconn, potential_input_methods, event_sender));
            let inner_ptr = Box::into_raw(inner);
            let client_data = inner_ptr as _;
            let destroy_callback =
                ffi::XIMCallback { client_data, callback: Some(xim_destroy_callback) };
            inner = unsafe { Box::from_raw(inner_ptr) };
            inner.destroy_callback = destroy_callback;
            (inner, client_data)
        };

        let xconn = Arc::clone(&inner.xconn);

        let input_method = inner.potential_input_methods.open_im(
            &xconn,
            Some(&|| {
                let _ = unsafe { set_instantiate_callback(&xconn, client_data) };
            }),
        );

        let is_fallback = input_method.is_fallback();
        if let Some(input_method) = input_method.ok() {
            inner.is_fallback = is_fallback;
            unsafe {
                let result = set_destroy_callback(&xconn, input_method.im, &inner)
                    .map_err(ImeCreationError::SetDestroyCallbackFailed);
                if result.is_err() {
                    let _ = close_im(&xconn, input_method.im);
                }
                result?;
            }
            inner.im = Some(input_method);
            Ok(Ime { xconn, inner })
        } else {
            Err(ImeCreationError::OpenFailure(Box::new(inner.potential_input_methods)))
        }
    }

    pub fn is_destroyed(&self) -> bool {
        self.inner.is_destroyed
    }

    // This pattern is used for various methods here:
    // Ok(_) indicates that nothing went wrong internally
    // Ok(true) indicates that the action was actually performed
    // Ok(false) indicates that the action is not presently applicable
    pub fn create_context(
        &mut self,
        window: ffi::Window,
        with_ime: bool,
    ) -> Result<bool, ImeContextCreationError> {
        if with_ime {
            self.inner.allowed_windows.insert(window);
        } else {
            self.inner.allowed_windows.remove(&window);
        }

        let context = if self.is_destroyed() {
            // Create empty entry in map, so that when IME is rebuilt, this window has a context.
            None
        } else {
            let im = self.inner.im.as_ref().unwrap();

            let context = unsafe {
                ImeContext::new(
                    &self.inner.xconn,
                    im,
                    window,
                    None,
                    self.inner.event_sender.clone(),
                    with_ime,
                )?
            };

            let event = if context.is_allowed() { ImeEvent::Enabled } else { ImeEvent::Disabled };
            self.inner.event_sender.send((window, event)).expect("Failed to send enabled event");

            Some(context)
        };

        self.inner.contexts.insert(window, context);
        Ok(!self.is_destroyed())
    }

    pub fn get_context(&self, window: ffi::Window) -> Option<ffi::XIC> {
        if self.is_destroyed() || !self.inner.allowed_windows.contains(&window) {
            return None;
        }
        if let Some(Some(context)) = self.inner.contexts.get(&window) {
            context.is_allowed().then_some(context.ic)
        } else {
            None
        }
    }

    pub fn remove_context(&mut self, window: ffi::Window) -> Result<bool, XError> {
        self.inner.focused_windows.remove(&window);
        self.inner.allowed_windows.remove(&window);
        if let Some(Some(context)) = self.inner.contexts.remove(&window) {
            unsafe {
                self.inner.destroy_ic_if_necessary(context.ic)?;
            }
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub fn focus(&mut self, window: ffi::Window) -> Result<bool, XError> {
        self.inner.focused_windows.insert(window);
        if self.is_destroyed() || !self.inner.allowed_windows.contains(&window) {
            return Ok(false);
        }
        if let Some(&mut Some(ref mut context)) = self.inner.contexts.get_mut(&window) {
            if !context.is_allowed() {
                return Ok(false);
            }
            context.focus(&self.xconn)?;
            self.xconn.flush_requests()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub fn unfocus(&mut self, window: ffi::Window) -> Result<bool, XError> {
        self.inner.focused_windows.remove(&window);
        if self.is_destroyed() {
            return Ok(false);
        }
        if let Some(&mut Some(ref mut context)) = self.inner.contexts.get_mut(&window) {
            context.unfocus(&self.xconn).map(|_| true)
        } else {
            Ok(false)
        }
    }

    pub fn send_xim_spot(&mut self, window: ffi::Window, x: i16, y: i16) {
        if self.is_destroyed() {
            return;
        }
        if let Some(&mut Some(ref mut context)) = self.inner.contexts.get_mut(&window) {
            context.set_spot(&self.xconn, x as _, y as _);
        }
    }

    pub fn set_ime_allowed(&mut self, window: ffi::Window, allowed: bool) {
        let was_allowed = self.inner.allowed_windows.contains(&window);
        if allowed {
            self.inner.allowed_windows.insert(window);
        } else {
            self.inner.allowed_windows.remove(&window);
        }

        if self.is_destroyed() {
            if let Some(Some(context)) = self.inner.contexts.get_mut(&window) {
                context.set_allowed(allowed);
            }
            if was_allowed && !allowed {
                self.inner
                    .event_sender
                    .send((window, ImeEvent::Disabled))
                    .expect("Failed to send disabled event");
            }
            return;
        }

        let was_focused = self.inner.focused_windows.contains(&window);

        if let Some(Some(context)) = self.inner.contexts.get_mut(&window) {
            if allowed == context.is_allowed() {
                return;
            }
            // Rune: once this window has a preedit-capable XIC, keep it alive across
            // `set_ime_allowed(false/true)` transitions instead of calling `XDestroyIC` +
            // `XCreateIC`. Destroying the XIC deletes the input context in fcitx5 and
            // resets its active input method back to the default layout on every focus loss.
            if context.has_preedit_style() {
                if allowed {
                    context.set_allowed(true);
                    if was_focused {
                        if let Err(err) = context.focus(&self.xconn) {
                            crate::tracing::warn!("failed to focus X11 input context: {err:?}");
                        }
                    }
                } else {
                    context.set_allowed(false);
                    if let Err(err) = context.reset(&self.xconn) {
                        crate::tracing::warn!("failed to reset X11 input context: {err:?}");
                    }
                    if let Err(err) = context.unfocus(&self.xconn) {
                        crate::tracing::warn!("failed to unfocus X11 input context: {err:?}");
                    }
                }
                if let Err(err) = self.xconn.flush_requests() {
                    crate::tracing::warn!("failed to flush X11 IME requests: {err:?}");
                }
                let event = if allowed { ImeEvent::Enabled } else { ImeEvent::Disabled };
                self.inner
                    .event_sender
                    .send((window, event))
                    .expect("Failed to send enabled event");
                return;
            }
        }

        let prev_spot = match self.inner.contexts.get(&window) {
            Some(Some(context)) => {
                (context.ic_spot.x != 0 || context.ic_spot.y != 0).then_some(context.ic_spot)
            },
            _ => None,
        };

        // Remove context for that window without dropping its focus or allowed tracking.
        if let Some(Some(context)) = self.inner.contexts.remove(&window) {
            if let Err(err) = unsafe { self.inner.destroy_ic_if_necessary(context.ic) } {
                crate::tracing::warn!("failed to destroy X11 input context: {err:?}");
            }
        }

        // Create new context supporting IME input and restore focus/spot immediately so the
        // replacement XIC is active before the next KeyPress arrives.
        match self.create_context(window, allowed) {
            Ok(_) => {
                if let Some(spot) = prev_spot {
                    self.send_xim_spot(window, spot.x, spot.y);
                }
                if was_focused {
                    if let Err(err) = self.focus(window) {
                        crate::tracing::warn!("failed to focus X11 input context: {err:?}");
                    }
                } else if let Err(err) = self.xconn.flush_requests() {
                    crate::tracing::warn!("failed to flush X11 IME requests: {err:?}");
                }
            },
            Err(err) => {
                self.inner.contexts.insert(window, None);
                crate::tracing::warn!("failed to recreate X11 input context: {err:?}");
            },
        }
    }

    pub fn is_ime_allowed(&self, window: ffi::Window) -> bool {
        if self.is_destroyed() || !self.inner.allowed_windows.contains(&window) {
            false
        } else if let Some(Some(context)) = self.inner.contexts.get(&window) {
            context.is_allowed()
        } else {
            false
        }
    }
}

impl Drop for Ime {
    fn drop(&mut self) {
        unsafe {
            let _ = self.inner.destroy_all_contexts_if_necessary();
            let _ = self.inner.close_im_if_necessary();
        }
    }
}
