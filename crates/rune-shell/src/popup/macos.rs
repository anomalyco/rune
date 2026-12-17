//! Native macOS out-of-window floating GPU popup backend (`NSPanel` + Metal `CAMetalLayer`)
//! for [`crate::popup::PopupHost`].

#[doc(hidden)] pub mod backend;
#[doc(hidden)] pub mod geometry;
#[doc(hidden)] pub mod input;
#[doc(hidden)] pub mod lifecycle;
#[doc(hidden)] pub mod panel;
#[doc(hidden)] pub mod surface;

#[doc(hidden)] pub use backend::MacPopupBackend;
