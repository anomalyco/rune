//! Compatibility re-export shim for overlay lifecycle hooks hosted in
//! [`crate::overlay::runtime_hooks`].

#[cfg(test)]
pub(crate) use crate::overlay::runtime_hooks::overlay;
pub(crate) use crate::overlay::runtime_hooks::{
    connect_overlay_batch, has_pending_overlays, overlay_registered, register_overlay,
    take_pending_overlays,
};
