pub use rune_el::look_up::{LookUpAnchor, LookUpRequest};
pub(crate) use rune_el::look_up::{MAX_LOOK_UP_BYTES, PendingLookUp, macos_placement, sanitize_term};

impl crate::runtime::RuntimeCore {
    pub(crate) fn resolve_look_up_anchor(&self, anchor: &LookUpAnchor) -> Option<[f32; 4]> {
        let view_rect = match anchor {
            LookUpAnchor::Key(key) => self.anchor_rect(key)?,
            &LookUpAnchor::Point(x, y) => {
                if !x.is_finite() || !y.is_finite() {
                    return None;
                }
                [x, y, 0.0, 0.0]
            }
            &LookUpAnchor::Rect([x, y, w, h]) => {
                if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() {
                    return None;
                }
                [x, y, w.max(0.0), h.max(0.0)]
            }
            _ => return None,
        };
        Some(self.to_window(view_rect))
    }

    pub(crate) fn queue_look_ups(&mut self, pending: Vec<PendingLookUp>) {
        if pending.is_empty() || crate::compose::offscreen_dialogs_suppressed() {
            return;
        }
        // Drain and discard on non-Apple live hosts so the queue never grows unboundedly.
        if self.host.open_urls_natively && !cfg!(any(target_os = "macos", target_os = "ios")) {
            return;
        }
        for item in pending {
            let rect = self.resolve_look_up_anchor(&item.anchor);
            self.host
                .push_look_up_request(LookUpRequest::new(item.term, item.anchor, rect));
        }
    }
}

#[cfg(test)]
#[path = "look_up_tests.rs"]
mod tests;