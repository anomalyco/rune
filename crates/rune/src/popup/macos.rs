//! Native macOS out-of-window floating GPU popup backend (`NSPanel` + Metal `CAMetalLayer`)
//! for [`crate::popup::PopupHost`].

mod backend;
pub(crate) mod geometry;
mod input;
pub(crate) mod lifecycle;
mod panel;
mod surface;

pub(crate) use backend::MacPopupBackend;
