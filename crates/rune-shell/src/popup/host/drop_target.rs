//! Native external file/text drop-target synchronization and `FileStep` routing for [`PopupHost`].
//!
//! Popups register a native drop target only while mapped, non-passive, and mounting at least one
//! file or text drop target in their live view tree. Passive popups (such as hover preview cards)
//! and popups without drop handlers stay unregistered so drags pass through cleanly.

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
mod imp {
    use rune_host::overlay::input::drop_target::NativeDropKey;
    use rune_host::window::chrome::platform_sync::should_publish_drop_feedback;

    use crate::popup::PopupId;
    use crate::time::Instant;
    use crate::window::{FileDrop, FileStep};

    use super::super::PopupHost;
    use super::super::backend::PopupDropInterest;
    use super::super::content::PopupContent;

    /// Per-popup drop-target registration snapshot and gathered `FileDrop` state.
    #[derive(Default)]
    pub(in super::super) struct PopupDropState {
        last_key: Option<NativeDropKey>,
        interest: PopupDropInterest,
        files: FileDrop,
    }

    impl PopupContent {
        /// Queues one native [`FileStep`] into this popup's retained `RuntimeCore`.
        pub(in super::super) fn file_drop(&mut self, step: FileStep) -> bool {
            self.drop_target.files.dispatch_steps(
                self.inner.core_mut(),
                vec![step],
                |_| None,
                |_| None,
            )
        }
    }

    impl PopupHost {
        /// Routes a native [`FileStep`] into a non-shared popup's retained runtime.
        pub(in super::super) fn route_file_drop(
            &mut self,
            id: PopupId,
            step: FileStep,
            now: Instant,
        ) {
            if !self
                .entries
                .get(&id)
                .is_some_and(|e| e.state.is_open() && !e.passive)
            {
                return;
            }
            let Some((rect, scale)) = self.mapped_geometry(id) else {
                return;
            };
            let dark = self.system_dark;
            let srgb = self.srgb_blend;
            let queued = self
                .entries
                .get_mut(&id)
                .and_then(|e| e.content.as_deref_mut())
                .is_some_and(|content| {
                    content.ensure_laid_out(rect, scale, dark, srgb, now);
                    content.file_drop(step)
                });
            if queued {
                self.finish_content_input(id, rect, scale, now);
            }
        }

        /// Reconciles native drop-target registration, hovered `DropFeedback`, and pending
        /// `Tx::finish_drop` resolutions for every live popup.
        pub(in super::super) fn sync_drop_targets(&mut self) {
            if self.order.is_empty() {
                return;
            }
            let mut reset_retry = false;
            for idx in 0..self.order.len() {
                let id = self.order[idx];
                let Some(entry) = self.entries.get_mut(&id) else {
                    continue;
                };
                let eligible = entry.state.is_mapped() && !entry.passive;
                let Some(content) = entry.content.as_deref_mut() else {
                    continue;
                };
                let mut interest_change = None;
                if !eligible {
                    content.drop_target.last_key = None;
                    if !content.drop_target.interest.is_empty() {
                        content.drop_target.interest = PopupDropInterest::default();
                        interest_change = Some(PopupDropInterest::default());
                    }
                } else {
                    let key = NativeDropKey::from_runtime(content.inner.core());
                    if content.drop_target.last_key != Some(key) {
                        content.drop_target.last_key = Some(key);
                        let (files, text) = content.inner.core().drop_target_kinds();
                        let next = PopupDropInterest { files, text };
                        if next != content.drop_target.interest {
                            content.drop_target.interest = next;
                            interest_change = Some(next);
                        }
                    }
                }

                let active_interest = content.drop_target.interest;
                if interest_change.is_some_and(PopupDropInterest::is_empty)
                    && content.inner.core().dragging_files()
                {
                    content.inner.core_mut().drag_files_leave();
                    content.mark_deferred_dirty();
                    entry.frame_wait.on_new_work();
                    reset_retry = true;
                }

                let (publish_feedback, feedback, finishes) = if !active_interest.is_empty() {
                    let rt = content.inner.core_mut();
                    let publish = should_publish_drop_feedback(rt.files_held());
                    let fb = publish.then(|| rt.drop_feedback().cloned()).flatten();
                    let finishes = rt.take_drop_finishes();
                    (publish, fb, finishes)
                } else {
                    let _ = content.inner.core_mut().take_drop_finishes();
                    (false, None, Vec::new())
                };

                if let Some(next) = interest_change {
                    let wake = (!next.is_empty()).then(|| self.clipboard.waker()).flatten();
                    self.backend.as_mut().set_drop_interest(id, next, wake);
                }
                if publish_feedback {
                    self.backend
                        .as_mut()
                        .set_drop_feedback(id, feedback.as_ref());
                }
                for (_, op) in finishes {
                    self.backend.as_mut().finish_drop(id, op);
                }
            }
            if reset_retry {
                self.reset_frame_retry();
            }
        }
    }
}

#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
mod imp {
    #[derive(Default)]
    pub(in super::super) struct PopupDropState;

    impl super::super::PopupHost {
        #[inline]
        pub(in super::super) fn sync_drop_targets(&mut self) {}
    }
}

pub(super) use imp::PopupDropState;
