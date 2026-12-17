//! Audited X11 extensions (`RANDR`, `XInput2`, `XFIXES`, `SYNC`, `SHAPE`, `MIT-SHM`, `RENDER`,
//! `XKEYBOARD`, `DRI3`).

pub mod misc;
pub mod randr;
pub mod xinput;
pub mod xkb;

pub use misc::{dri3, render, shape, shm, sync, xfixes};