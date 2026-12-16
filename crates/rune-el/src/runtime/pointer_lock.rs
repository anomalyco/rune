use crate::PointerButtonEvent;
/// Buffered raw relative motion (summed logical points) and mouse button events collected while
/// programmatic pointer mode is active (`Tx::take_raw_pointer_motion`,
/// `Tx::take_raw_pointer_buttons`).
#[derive(Clone, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct RawPointerInput {
    pub motion: [f32; 2],
    #[doc(hidden)] pub buttons: Vec<PointerButtonEvent>,
}

impl RawPointerInput {
    #[inline] #[doc(hidden)] pub fn is_empty(&self) -> bool { self.motion == [0.0, 0.0] && self.buttons.is_empty() }
    #[inline] pub fn take_motion(&mut self) -> [f32; 2] { std::mem::take(&mut self.motion) }
    #[inline] #[doc(hidden)] pub fn take_buttons(&mut self) -> Vec<PointerButtonEvent> { std::mem::take(&mut self.buttons) }
}
