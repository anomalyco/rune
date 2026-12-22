//! Transactions, `update` lifecycle, `Tx` request latching and tracing hooks.
use super::*;

impl RuntimeCore {
    /// Takes and clears the pending clipboard write requested by a focused field or handler.
    #[inline]
    pub fn take_copy_request(&mut self) -> Option<crate::ClipboardWrite> {
        self.copy_request.take()
    }

    /// Takes and clears the pending window-close, quit, or relaunch request.
    #[inline]
    pub fn take_shell_request(&mut self) -> Option<Shell> {
        self.shell_request.take()
    }

    /// Takes and clears a pending consent-gated quit, relaunch, or cancel request.
    #[inline]
    #[doc(hidden)] pub fn take_quit_consent(&mut self) -> Option<crate::quit::QuitConsentTx> {
        self.quit_consent.take()
    }

    /// Whether a consent-gated quit, relaunch, or cancel request is pending.
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn has_quit_consent(&self) -> bool {
        self.quit_consent.is_some()
    }

    /// Starts an [`Runtime::update`] transaction with the clock reading now and begins its
    /// stall timer right before the app callback runs.
    #[doc(hidden)] pub fn begin_update(&self, app: &dyn ViewDriver) -> (Tx, crate::runtime::tooling_hooks::Stall) {
        // Its wakes count from now (`schedule_pending_wakes`), so its clock reads now too.
        let now = self.now_clock();
        let one = Tx {
            clock: now,
            wall_time_ns: Some(self.frame.wall_now_ns(now)),
            ..self.transaction(app)
        };
        (one, crate::runtime::tooling_hooks::Stall::start())
    }

    /// Finishes an [`Runtime::update`] / `update_if` / `update_if_ordered` call after its
    /// closure ran against `app.state`.
    #[doc(hidden)] pub fn finish_update(
        &mut self,
        app: &mut dyn AppDriver,
        stall: crate::runtime::tooling_hooks::Stall,
        mut one: Tx,
        changed: bool,
        ordered: bool,
    ) -> (bool, Option<std::num::NonZeroU64>) {
        stall.end_named("an `update` closure");
        let queued_before = self.frame.queue.len();
        let dirty_before = self.commit.dirty;
        let live_only = std::mem::take(&mut one.live_only);
        let local_only = live_only || one.local_only;
        if live_only {
            one.strip_live_only_motion();
        }
        let asked_retained = !live_only && one.take_cold(|cold| &mut cold.retained_only);
        let asked_tokens = asked_retained
            .then(|| one.cold())
            .flatten()
            .filter(|cold| {
                !cold.pick_reads.is_empty()
                    || !cold.highlight_reads.is_empty()
                    || !cold.gpu_resource_reads.is_empty()
            })
            .map(|cold| {
                cold.retained_invalidations
                    .iter()
                    .map(|t| (t.id(), t.pinned_generation()))
                    .collect::<Vec<_>>()
            });
        let had_cold = one.cold.is_some();
        let pending_picks_before = if had_cold {
            self.frame.pending.cold().map_or(0, |cold| cold.pick_reads.len())
        } else {
            0
        };
        let asked = if ordered { one.cold().and_then(|cold| cold.minimize_order) } else { None };
        let picks_dirtied = if had_cold {
            self.run_pick_reads(app, &mut one)
        } else {
            false
        };
        let minimize = if asked.is_some() && one.cold().and_then(|cold| cold.minimize_order) == asked {
            one.take_cold(|cold| &mut cold.minimize_order)
        } else {
            None
        };
        let cold_stale = one.cold().is_some_and(|cold| {
            one.frame_work()
                || cold.focus_to.is_some()
                || cold.menu_return_focus.is_some()
                || cold.keyboard_cues.is_some()
                || cold.window_frame.is_some()
                || cold.window_opacity.is_some()
                || cold.srgb_blend.is_some_and(|b| b != self.paint.srgb_blend())
                || cold.wide_color_depth.is_some_and(|d| d != self.paint.wide_color_depth())
                || cold.animated_images_paused.is_some_and(|p| p != self.images.animated_images_paused())
                || cold.font_smoothing.is_some_and(|m| m != self.text.font_smoothing())
                || (cold.wheel_glide == Some(false) && self.scroll.has_active_wheel_ease())
                || (cold.trackpad_momentum == Some(false) && self.scroll.trackpad_momentum() && self.has_active_trackpad_scroll())
                || self.changes_families(&one)
                || (cold.cancel_pointer && self.has_pointer_activity())
                || (cold.handoff_drag_out.is_some() && self.owns_active_app_drag())
                || cold.drag_window
                || cold.cursor_override.is_some_and(|c| c != self.pointer.cursor_override)
                || (self.host.titlebar.caption.is_some()
                    && cold.color_scheme.is_some_and(|scheme| {
                        let app = crate::runtime::host_hooks::app_color_scheme();
                        let next = self.host.theme_override.unwrap_or_else(|| scheme.effective_for_window(app)).is_dark(self.env.system_dark);
                        next != self.caption_dark_with_app(app)
                    }))
        });
        let mut stale = changed
            || picks_dirtied
            || (!dirty_before && self.commit.dirty)
            || (had_cold && self.frame.pending.cold().map_or(0, |cold| cold.pick_reads.len()) > pending_picks_before)
            || cold_stale
            || (one.blur && self.kbd.focus.path().is_some())
            || one.pointer_mode_set.is_some_and(|m| m != self.requested_pointer_mode());
        let _ = one.take_cold(|cold| &mut cold.retained_only);
        let tokens_owned = asked_retained
            && !picks_dirtied
            && one.cold().is_some_and(|cold| {
                let cur = &cold.retained_invalidations;
                !cur.is_empty()
                    && cur.iter().all(|t| self.commit.retained.owns_token(t))
                    && asked_tokens.as_deref().is_none_or(|req| {
                        !req.is_empty()
                            && req.iter().all(|&id| {
                                cur.iter().any(|t| (t.id(), t.pinned_generation()) == id)
                            })
                    })
            });
        self.latch_after_picks(app, &mut one);
        let retained_pending = self.commit.retained.has_pending_live();
        let latch_dirtied = !dirty_before && self.commit.dirty;
        let retained_only = tokens_owned && !latch_dirtied && retained_pending;
        stale |= latch_dirtied || self.frame.queue.len() > queued_before || retained_pending;
        if !changed && !self.needs_commit() && !one.frame_work() && self.frame.queue.len() == queued_before {
            let rechecks = one.take_cold(|cold| &mut cold.recheck_held_drag);
            stale |= self.arm_recheck_held_drags(rechecks);
        }
        // An update runs at `now_clock()` (`begin_update`); if a resting timer's frame is
        // still pending, cancel it so the upcoming frame polls at the newer clock instead of
        // running handlers at the earlier poll's clock.
        if std::mem::take(&mut one.request_poll) {
            one.wakes.push(std::time::Duration::ZERO);
        }
        self.cancel_timer_frame();
        merge(&mut self.frame.pending, one);
        let dirty_changed = changed && !live_only && !retained_only;
        self.commit.dirty |= dirty_changed;
        if dirty_changed { self.commit.note_state_mutated(); }
        else if changed && !live_only { self.commit.note_retained_state_mutated(); }
        if (dirty_changed || retained_pending) && !local_only {
            app.notify_state_changed();
        }
        if dirty_changed && !self.live_visible() {
            self.drop_images();
        }
        (stale, minimize)
    }

    /// Takes a `Tx::minimize` that `what` can't carry out, saying so in debug builds.
    #[doc(hidden)] pub fn ignore_minimize(&mut self, what: &str) {
        let field = self.host.minimize.field();
        self.minimize_step(crate::window::MinimizeEvent::Lost);
        if field && cfg!(debug_assertions) {
            eprintln!("rune: minimize ignored: {what} can't minimize");
        }
    }

    /// Latches a Tx's shell and clipboard requests for the shell, so `update`, a hidden poll
    /// and `on_close` reach the clipboard without a frame, and applies clipboard requests to a
    /// memory clipboard at once. A secret clear drops an earlier secret copy not yet written.
    #[inline]
    #[doc(hidden)] pub fn latch_requests(&mut self, app: &mut dyn AppDriver, tx: &mut Tx) {
        self.run_pick_reads(app, tx);
        self.latch_after_picks(app, tx);
    }

    /// Latches any `Tx::request_paste` calls from `tx` into the bounded FIFO paste queue so
    /// subsequent keystrokes in the same frame buffer behind them.
    #[doc(hidden)] pub fn latch_paste_requests(&mut self, tx: &mut Tx) {
        let count = tx.take_cold(|cold| &mut cold.paste);
        if count == 0 {
            return;
        }
        let target = self.paste_target();
        for _ in 0..count {
            self.queue_paste_request(target.clone());
        }
    }

    /// Latches programmatic focus requests (`Tx::blur`, `Tx::focus*`) so the next commit's
    /// `sync_requested_focus` applies them against the new view's accessors.
    #[doc(hidden)] pub fn latch_focus(&mut self, tx: &mut Tx) {
        if let Some(show) = tx.take_cold(|cold| &mut cold.keyboard_cues)
            && self.kbd.access_keys.set_cues_latched(show)
        {
            self.commit.dirty = true;
        }
        let return_op = tx.take_cold(|cold| &mut cold.menu_return_focus);
        if let Some(crate::el::MenuReturnFocusOp::Save) = return_op {
            self.kbd.access_keys.save_focus(self.focused_key());
        } else if let Some(crate::el::MenuReturnFocusOp::Clear) = return_op {
            self.kbd.access_keys.clear_saved_focus();
        }
        let had_explicit = tx.blur || tx.cold().is_some_and(|cold| cold.focus_to.is_some());
        if had_explicit || matches!(return_op, Some(crate::el::MenuReturnFocusOp::Restore)) {
            self.kbd.pending_virtual_focus = None;
        }
        if std::mem::take(&mut tx.blur) {
            if self.kbd.focus.path().is_some() {
                self.kbd.focus_request = Some(focus_machine::FocusRequest::Blur);
                self.commit.dirty = true;
            } else if matches!(
                self.kbd.focus_request,
                Some(focus_machine::FocusRequest::Focus(..) | focus_machine::FocusRequest::StepIn { .. })
            ) {
                self.kbd.focus_request = None;
            }
            // An explicit blur is not the temporary pointer-down blur of a scrim, and nothing
            // hands focus on from it: only a control the user blurred and then left does.
            self.kbd.focus.step(focus_machine::FocusEvent::Dropped);
            self.kbd.focus.step(focus_machine::FocusEvent::Settled);
        }
        if let Some((scope, key, ring, ask)) = tx.take_cold(|cold| &mut cold.focus_to) {
            self.kbd.focus_request = Some(match ask {
                crate::el::FocusAsk::NextIn | crate::el::FocusAsk::PreviousIn => {
                    focus_machine::FocusRequest::StepIn {
                        scope: scope.unwrap_or_default(),
                        backward: ask == crate::el::FocusAsk::PreviousIn,
                        ring,
                    }
                }
                _ => focus_machine::FocusRequest::Focus(scope, key, ring, ask),
            });
            self.commit.dirty = true;
        } else if !had_explicit && matches!(return_op, Some(crate::el::MenuReturnFocusOp::Restore)) {
            if let Some(saved) = self.kbd.access_keys.take_saved_focus() {
                self.kbd.focus_request = Some(focus_machine::FocusRequest::Focus(None, saved, true, crate::el::FocusAsk::Return));
                self.commit.dirty = true;
            } else if self.kbd.focus.path().is_some() {
                self.kbd.focus_request = Some(focus_machine::FocusRequest::Blur);
                self.commit.dirty = true;
            }
        }
    }

    /// [`Self::latch_requests`] once the pick callbacks have run.
    #[inline]
    #[doc(hidden)] pub fn latch_after_picks(&mut self, app: &mut dyn AppDriver, tx: &mut Tx) {
        if tx.cold.is_none() {
            if tx.blur {
                self.latch_focus(tx);
            }
            if let Some(mode) = tx.pointer_mode_set.take() {
                self.set_pointer_mode(mode);
            }
            if self.memory_clipboard().is_some() {
                crate::runtime::host_hooks::clipboard_flush_memory(self);
            }
            self.sync_live_page_url();
            return;
        }
        self.latch_after_picks_cold(app, tx);
        self.sync_live_page_url();
    }

    #[cold]
    #[inline(never)]
    fn latch_after_picks_cold(&mut self, app: &mut dyn AppDriver, tx: &mut Tx) {
        if let Some(picked) = tx.take_cold(|cold| &mut cold.field_menu_resolution) {
            self.latch_field_menu_resolution(app, picked, tx);
        }
        if let Some(picked) = tx.take_cold(|cold| &mut cold.popup_menu_resolution) {
            self.latch_popup_menu_resolution(app, picked, tx);
        }
        self.latch_drop_finishes(tx);
        let touch_handle_ops = tx.take_cold(|cold| &mut cold.touch_handle_ops);
        if !touch_handle_ops.is_empty() {
            self.apply_touch_handle_ops(app, touch_handle_ops);
        }
        self.shell_request = self.shell_request.max(tx.take_cold(|cold| &mut cold.shell));
        if let Some(next) = tx.take_cold(|cold| &mut cold.quit_consent) {
            self.quit_consent = Some(match self.quit_consent {
                Some(prev) => prev.merge(next),
                None => next,
            });
        }
        self.host.user_close_request |= tx.take_cold(|cold| &mut cold.user_close_request);
        self.host.urgent_frame |= tx.take_cold(|cold| &mut cold.urgent_frame);
        if let Some(max) = tx.take_cold(|cold| &mut cold.hold_frame) {
            self.host.hold_frame = crate::window::frame_hold::merge_hold_duration(self.host.hold_frame, max);
        }
        if tx.take_cold(|cold| &mut cold.minimize_order).is_some() { self.minimize_step(crate::window::MinimizeEvent::Asked); }
        self.host.titlebar.toggle_maximized |= tx.take_cold(|cold| &mut cold.toggle_maximized);
        if let Some(req) = tx.take_cold(|cold| &mut cold.full_screen) { self.host.titlebar.full_screen = Some(req); }
        let keys = tx.take_cold(|cold| &mut cold.keys);
        if !crate::compose::offscreen_refusal_keys_suppressed() {
            for ev in keys { self.key(ev); }
        }
        self.latch_keymap(tx);
        self.latch_playground(app, tx);
        for prefix in tx.take_cold(|cold| &mut cold.evict_memos) { self.invalidate_memos_by_prefix(&prefix); }
        for token in tx.take_cold(|cold| &mut cold.retained_invalidations) {
            if token.invalidate() && !self.commit.retained.owns_token(&token) {
                self.commit.dirty = true;
            }
        }
        let open_urls = tx.take_cold(|cold| &mut cold.open_urls);
        if !open_urls.is_empty() { self.open_urls(open_urls); }
        let history_urls = tx.take_cold(|cold| &mut cold.history_urls);
        if !history_urls.is_empty() { self.apply_history_urls(history_urls); }
        let history_backs = tx.take_cold(|cold| &mut cold.history_backs);
        if history_backs > 0 { self.apply_history_backs(history_backs); }
        let open_paths = tx.take_cold(|cold| &mut cold.open_paths);
        if !open_paths.is_empty() { self.open_paths(open_paths); }
        let open_with_paths = tx.take_cold(|cold| &mut cold.open_with_paths);
        if !open_with_paths.is_empty() { self.open_paths_with(open_with_paths); }
        let trash_paths = tx.take_cold(|cold| &mut cold.trash_paths);
        if !trash_paths.is_empty() { self.trash_paths(trash_paths); }
        let quick_look_paths = tx.take_cold(|cold| &mut cold.quick_look_paths);
        if !quick_look_paths.is_empty() { self.quick_look_paths(quick_look_paths); }
        let look_ups = tx.take_cold(|cold| &mut cold.look_ups);
        if !look_ups.is_empty() { self.queue_look_ups(look_ups); }
        let url_schemes = tx.take_cold(|cold| &mut cold.url_schemes);
        if !url_schemes.is_empty() { self.host.handle_url_scheme_requests(url_schemes); }
        if tx.take_cold(|cold| &mut cold.register_remote_notifications) {
            #[cfg(any(target_os = "ios", target_os = "macos"))]
            if self.host.open_urls_natively {
                crate::runtime::host_hooks::ios_register_remote_notifications();
            }
        }
        let shared_windows = tx.take_cold(|cold| &mut cold.shared_windows);
        if !shared_windows.is_empty() { self.host.pending_shared_windows.extend(shared_windows); }
        if let Some((order, key)) = tx.take_cold(|cold| &mut cold.focus_window) {
            self.host.queue_focus_window(order, key);
        }
        if let Some((order, req)) = tx.take_cold(|cold| &mut cold.app_hide) {
            self.host.latch_app_hide(order, req);
        }
        if tx.take_cold(|cold| &mut cold.clear_secret) {
            if self.copy_request.as_ref().is_some_and(crate::ClipboardWrite::is_secret) { self.copy_request = None; }
            self.edit.clear_secret_request = true;
            self.edit.pill_copy = None;
            self.edit.clear_single_caret_cache();
        }
        for superseded in tx.take_cold(|cold| &mut cold.superseded_copy_images).into_iter().filter_map(|cb| cb.take()) {
            self.edit.next_clipboard_read += 1;
            let id = self.edit.next_clipboard_read;
            self.edit.copy_image_callbacks.push((id, superseded));
            self.copy_image_result(id, Err(crate::CopyImageError::Superseded));
        }
        if let Some(mut copy) = tx.take_cold(|cold| &mut cold.copy) {
            if let Some(prev) = self.copy_request.as_mut() {
                prev.fire_lost();
                if let Some(prev_id) = prev.take_copy_image_id() {
                    self.copy_image_result(prev_id, Err(crate::CopyImageError::Superseded));
                }
            }
            if let Some(cb) = tx.take_cold(|cold| &mut cold.copy_image_callback).and_then(|cb| cb.take()) {
                self.edit.next_clipboard_read += 1;
                let id = self.edit.next_clipboard_read;
                self.edit.copy_image_callbacks.push((id, cb));
                copy.set_copy_image_id(id);
            }
            self.edit.pill_copy = (!copy.is_secret())
                .then(|| copy.content().html())
                .flatten()
                .filter(|h| h.contains("<span data-pill="))
                .map(|h| {
                    let frag = crate::TextEdit::from_html(h);
                    (
                        rune_core::zeroize::Zeroizing::new(copy.content().text().to_owned()),
                        frag.pills().map(|(r, id)| (r, id.to_owned())).collect::<Vec<_>>(),
                    )
                })
                .filter(|(_, pills)| !pills.is_empty());
            self.copy_request = Some(copy);
        }
        self.latch_paste_requests(tx);
        let primary = tx.take_cold(|cold| &mut cold.primary_selection);
        #[cfg(any(target_os = "linux", any(test, feature = "test-helpers")))]
        if let Some(provider) = primary { self.offer_primary(app, provider); }
        #[cfg(not(any(target_os = "linux", any(test, feature = "test-helpers"))))]
        let _ = primary;
        let clipboard_reads = tx.take_cold(|cold| &mut cold.clipboard_reads);
        if !clipboard_reads.is_empty() {
            #[cfg(any(target_os = "linux", any(test, feature = "test-helpers")))]
            let mut own_primary: Option<Option<Option<String>>> = None;
            #[cfg(not(any(target_os = "linux", any(test, feature = "test-helpers"))))]
            let own_primary: Option<Option<String>> = None;
            for pending in clipboard_reads {
                match pending {
                    crate::el::PendingClipboardRead::Content(read) => {
                        if let Some(read) = read.take() {
                            self.edit.next_clipboard_read += 1;
                            let id = self.edit.next_clipboard_read;
                            self.edit.clipboard_reads.push((id, false, read));
                            self.edit.clipboard_read_requests.push(crate::ClipboardReadRequest::from_parts(id, crate::ClipboardReadKind::Content));
                        }
                    }
                    crate::el::PendingClipboardRead::Formats(read) => {
                        if let Some(read) = read.take() {
                            self.edit.next_clipboard_read += 1;
                            let id = self.edit.next_clipboard_read;
                            self.edit.clipboard_formats_reads.push((id, false, read));
                            self.edit.clipboard_read_requests.push(crate::ClipboardReadRequest::from_parts(id, crate::ClipboardReadKind::Formats));
                        }
                    }
                    crate::el::PendingClipboardRead::Format { mime, cb } => {
                        if let Some(read) = cb.take() {
                            self.edit.next_clipboard_read += 1;
                            let id = self.edit.next_clipboard_read;
                            self.edit.clipboard_format_reads.push((id, false, read));
                            self.edit.clipboard_read_requests.push(crate::ClipboardReadRequest::from_parts(id, crate::ClipboardReadKind::Format { mime }));
                        }
                    }
                    crate::el::PendingClipboardRead::PrimarySelection(read) => {
                        if let Some(read) = read.take() {
                            self.edit.next_clipboard_read += 1;
                            let id = self.edit.next_clipboard_read;
                            self.edit.primary_reads.push((id, false, read));
                            #[cfg(any(target_os = "linux", any(test, feature = "test-helpers")))]
                            let own = own_primary.get_or_insert_with(|| {
                                self.owns_in_process_primary().then(|| self.owned_primary_text(app))
                            });
                            #[cfg(not(any(target_os = "linux", any(test, feature = "test-helpers"))))]
                            let own = &own_primary;
                            if let Some(text) = own {
                                let _ = self.primary_read_result(id, text.clone());
                            } else {
                                self.edit.clipboard_read_requests.push(crate::ClipboardReadRequest::from_parts(id, crate::ClipboardReadKind::PrimarySelection));
                            }
                        }
                    }
                    crate::el::PendingClipboardRead::PrimarySelectionFormat { mime, cb } => {
                        if let Some(read) = cb.take() {
                            self.edit.next_clipboard_read += 1;
                            let id = self.edit.next_clipboard_read;
                            self.edit.clipboard_format_reads.push((id, false, read));
                            #[cfg(any(target_os = "linux", any(test, feature = "test-helpers")))]
                            let own = own_primary.get_or_insert_with(|| {
                                self.owns_in_process_primary().then(|| self.owned_primary_text(app))
                            });
                            #[cfg(not(any(target_os = "linux", any(test, feature = "test-helpers"))))]
                            let own = &own_primary;
                            if let Some(text) = own {
                                let bytes = (crate::clipboard::is_valid_mime(&mime)
                                    && crate::clipboard::is_plain_text_mime(&mime))
                                    .then(|| text.as_ref().map(|t| t.as_bytes().to_vec()))
                                    .flatten();
                                let _ = self.format_read_result(id, bytes);
                            } else {
                                self.edit.clipboard_read_requests.push(crate::ClipboardReadRequest::from_parts(id, crate::ClipboardReadKind::PrimarySelectionFormat { mime }));
                            }
                        }
                    }
                }
            }
        }
        self.latch_popups(app, tx);
        for request in tx.take_cold(|cold| &mut cold.file_dialogs).into_iter().filter_map(|call| call.take()) {
            self.request_file_dialog(request);
        }
        for request in tx.take_cold(|cold| &mut cold.shares).into_iter().filter_map(|call| call.take()) {
            self.request_share(request);
        }
        for request in tx.take_cold(|cold| &mut cold.user_presence).into_iter().filter_map(|call| call.take()) {
            self.request_user_presence(request);
        }
        if cfg!(feature = "hot") || crate::el::used::frame_capture_used() {
            for request in tx.take_cold(|cold| &mut cold.frame_captures) {
                self.host.frame_captures.enqueue(request);
            }
        }
        for request in tx.take_cold(|cold| &mut cold.after_presented) {
            self.host.after_presented.enqueue(request);
        }
        for request in tx.take_cold(|cold| &mut cold.anim_completions) {
            self.motion.completions.register(request);
        }
        for request in tx.take_cold(|cold| &mut cold.subtree_captures) {
            self.request_subtree_capture(request);
        }
        if tx.take_cold(|cold| &mut cold.release_damage_copy) {
            self.host.companion.request_release_damage_copy();
        }
        if tx.take_cold(|cold| &mut cold.cold_trim) {
            self.host.companion.request_cold_trim();
        }
        let gpu_reads = tx.take_cold(|cold| &mut cold.gpu_resource_reads);
        if !gpu_reads.is_empty() {
            self.host.companion.push_gpu_resource_reads(gpu_reads);
        }
        let prewarm_shaders = tx.take_cold(|cold| &mut cold.prewarm_shaders);
        if !prewarm_shaders.is_empty() {
            self.host.companion.push_prewarm_shaders(prewarm_shaders);
        }
        if let Some(mode) = tx.take_cold(|cold| &mut cold.font_smoothing) { self.set_font_smoothing(mode); }
        if tx.take_cold(|cold| &mut cold.fonts_added) { self.follow_font_families(); }
        if let Some((sans, mono)) = tx.take_cold(|cold| &mut cold.font_families) { self.set_font_families(&sans, &mono); }
        if let Some(emoji) = tx.take_cold(|cold| &mut cold.emoji_family) { self.set_emoji_family(emoji.as_deref()); }
        if let Some(map) = tx.take_cold(|cold| &mut cold.script_fallbacks) { self.set_script_fallback_map(map); }
        let script_updates = tx.take_cold(|cold| &mut cold.script_fallback_updates);
        for (tag, fam) in script_updates { self.set_script_fallback(tag, fam.as_deref()); }
        let family_feature_updates = tx.take_cold(|cold| &mut cold.family_feature_updates);
        for (family, feats) in family_feature_updates { self.set_family_feature_list(&family, feats); }
        if let Some(srgb) = tx.take_cold(|cold| &mut cold.srgb_blend) { self.set_srgb_blend(srgb); }
        if let Some(depth) = tx.take_cold(|cold| &mut cold.wide_color_depth) { self.set_wide_color_depth(depth); }
        if let Some(paused) = tx.take_cold(|cold| &mut cold.animated_images_paused) { self.set_animated_images_paused(paused); }
        if let Some(on) = tx.take_cold(|cold| &mut cold.wheel_glide) { self.set_wheel_glide(on); }
        if let Some(curve) = tx.take_cold(|cold| &mut cold.wheel_curve) { self.set_wheel_curve(curve); }
        if let Some(on) = tx.take_cold(|cold| &mut cold.trackpad_momentum) { self.set_trackpad_momentum(on); }
        #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
        if let Some(rewind) = tx.take_cold(|cold| &mut cold.rewind) { self.motion.set_rewind(rewind); }
        self.latch_focus(tx);
        if tx.take_cold(|cold| &mut cold.cancel_pointer) {
            drop(tx.take_cold(|cold| &mut cold.handoff_drag_out));
            self.cancel_pointer();
        } else if let Some(item) = tx.take_cold(|cold| &mut cold.handoff_drag_out) {
            self.handoff_active_app_drag_with_item(item);
        }
        if tx.take_cold(|cold| &mut cold.recover_panic) { self.recover_panic_at(self.now_clock()); }
        for key in tx.take_cold(|cold| &mut cold.recover_panic_at) { self.recover_panic_boundary(&key); }
        if let Some(mode) = tx.pointer_mode_set.take() { self.set_pointer_mode(mode); }
        if tx.take_cold(|cold| &mut cold.drag_window) {
            self.host.titlebar.action = Some(crate::TitlebarAction::Drag);
        }
        if let Some(cursor) = tx.take_cold(|cold| &mut cold.cursor_override) {
            self.pointer.cursor_override = cursor;
        }
        if let Some(title) = tx.take_cold(|cold| &mut cold.title) {
            let changed = self.host.window_title.current() != Some(title.as_str());
            self.host.window_title.set(title);
            if changed && self.host.titlebar.caption.is_some_and(|c| c.system_bar) {
                self.commit.dirty = true;
            }
        }
        if let Some(scheme) = tx.take_cold(|cold| &mut cold.color_scheme) { self.set_color_scheme(scheme); self.host.window_color_scheme = Some(scheme); }
        if let Some(backdrop) = tx.take_cold(|cold| &mut cold.window_backdrop) { self.host.window_backdrop_request = Some(backdrop); }
        if let Some(transparent) = tx.take_cold(|cold| &mut cold.window_transparent) { self.host.window_transparent_request = Some(transparent); }
        if let Some(anchor) = tx.take_cold(|cold| &mut cold.resize_anchor) { self.host.resize_anchor = anchor; self.host.window_resize_anchor = Some(anchor); }
        if let Some(limits) = tx.take_cold(|cold| &mut cold.window_size_limits) { self.host.window_size_limits = Some(limits); }
        if let Some(ratio) = tx.take_cold(|cold| &mut cold.window_aspect_ratio) { self.host.window_aspect_ratio = Some(ratio); }
        if let Some(keep_awake) = tx.take_cold(|cold| &mut cold.keep_awake) { self.host.keep_awake = keep_awake; self.host.window_keep_awake = Some(keep_awake); }
        if let Some(inhibit) = tx.take_cold(|cold| &mut cold.inhibit_shortcuts) { self.host.inhibit_shortcuts = inhibit; self.host.window_inhibit_shortcuts = Some(inhibit); }

        if let Some(path) = tx.take_cold(|cold| &mut cold.represented_file) { self.host.represented_file.set(rune_el::runtime_pods::window::normalize_represented_file(path)); }
        if let Some(edited) = tx.take_cold(|cold| &mut cold.document_edited) { self.host.document_edited.set(edited); }
        if let Some(confirm) = tx.take_cold(|cold| &mut cold.confirm_leave) { self.host.confirm_leave.set(confirm); }
        if let Some(chrome) = tx.take_cold(|cold| &mut cold.system_chrome) {
            if self.host.system_chrome == crate::runtime::window_requests::Latched::Unset && chrome == crate::SystemChrome::default() {
                self.host.system_chrome.seed(chrome);
            } else {
                self.host.system_chrome.set(chrome);
            }
            self.host.system_chrome_cell.set(self.system_chrome());
        }
        let announcements = tx.take_cold(|cold| &mut cold.announcements);
        if !announcements.is_empty() {
            let a11y_active = self.host.a11y_slot().is_some() || cfg!(target_arch = "wasm32");
            for (text, how) in announcements {
                self.host.announcement.say(text, how, a11y_active);
            }
        }
        let haptics = tx.take_cold(|cold| &mut cold.haptics);
        if !haptics.is_empty() {
            let now = self.now_clock();
            self.host.haptics.push_at(haptics, now);
        }
        if let Some(mut request) = tx.take_cold(|cold| &mut cold.window_frame) {
            request.spring = request.resolve_tx_spring(tx.commit.snaps(), self.reduced_motion, tx.motion.map(MotionSource::spring));
            self.host.window_frame = Some(self.host.window_frame.unwrap_or_default().merge(request));
        }
        if let Some(opacity) = tx.take_cold(|cold| &mut cold.window_opacity) {
            let spring = rune_el::runtime_pods::window::resolve_tx_opacity_spring(tx.commit.snaps(), self.reduced_motion, tx.motion.map(MotionSource::spring), tx.color_motion);
            self.host.window_opacity = Some(crate::window::opacity::OpacityRequest::new(opacity, spring));
        }
        crate::runtime::host_hooks::clipboard_flush_memory(self);
    }

    /// Takes only the pending `Tx::drag_resize_window` edge from `host.window_frame` so
    /// synchronous pre-dispatch callers leave concurrent size/center requests intact.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn take_window_resize_drag(&mut self) -> Option<crate::ResizeEdge> {
        let req = self.host.window_frame.as_mut()?;
        let edge = req.resize_drag.take()?;
        if !req.has_frame_change() {
            self.host.window_frame = None;
        }
        Some(edge)
    }

    pub fn tracing(&self) -> bool { self.frame.tracing_channels() || self.scene.tracing() }

    /// Attaches or replaces the scene's motion-lint trace writer.
    pub fn set_trace(&mut self, trace: Option<rune_motion::MotionTrace>) {
        if trace.is_some() {
            self.ensure_all_implicit_mounted();
        }
        self.scene.set_trace(trace);
    }

    /// Detaches and returns the scene's motion-lint trace writer, if any.
    pub fn take_trace(&mut self) -> Option<rune_motion::MotionTrace> {
        self.scene.take_trace()
    }

    /// Refreshes the focus snapshot fields on `tx` together so [`Tx::focused`],
    /// [`Tx::focused_path`], [`Tx::text_focused`], and [`Tx::focus_within`] stay consistent.
    #[doc(hidden)] pub fn refresh_tx_focus(&self, tx: &mut Tx) {
        let Some(path) = self.kbd.focus.path() else {
            tx.focused = None;
            tx.text_focused = false;
            tx.focused_path = None;
            tx.focused_link = None;
            clear_tx_focus_cache(self.host.companion.runtime_id());
            self.attach_tx_keymap_snapshot(tx);
            return;
        };
        let focused_at = self.focused_index();
        let link = focused_at.and_then(|i| {
            let k = self.edit.link_focus()?;
            self.tree.node(i).text_spec()?.cold.links.get(k).map(|l| l.id.as_str())
        });
        let decoded;
        let key = if let Some(id) = link {
            id
        } else if let Some(k) = focused_at.and_then(|i| self.tree.node(i).key.as_deref()) {
            k
        } else {
            let last = path.rsplit('/').next().unwrap_or(path);
            decoded = element_path::decode_key_segment(last);
            decoded.as_deref().unwrap_or(last)
        };
        let (focused, focused_path, focused_link) =
            cached_tx_focus(self.host.companion.runtime_id(), path, key, link);
        tx.focused = Some(focused);
        tx.text_focused = self.text_focused_at(focused_at, path);
        tx.focused_path = Some(focused_path);
        tx.focused_link = focused_link;
        self.attach_tx_keymap_snapshot(tx);
    }

    #[doc(hidden)] pub fn transaction(&self, app: &dyn ViewDriver) -> Tx {
        let (selection, virtual_selection) = self.selection_state_snapshot(app);
        let mut tx = Tx { mods: self.kbd.held_mods, key_modifier_state: self.kbd.key_modifier_state, key_platform: Some(self.kbd.key_platform), selection,
            input_time: crate::input::time::current(), frame_id: self.frame.active_frame_id(), clock: self.polled_at(), wall_time_ns: Some(self.frame.wall_now_ns(self.polled_at())), t: self.t, scale: self.env.scale, double_click_interval: self.double_click_interval, focus_visible: self.kbd.focus.keyboard(), keyboard_focus_only: self.commit.defaults.keyboard_focus_only, keyboard_cues_latched: self.kbd.access_keys.cues_latched(),
            hover: self.hover_snapshot(),
            assistive: self.host.a11y.is_some() || cfg!(target_arch = "wasm32"), system_screen_reader: self.host.system_screen_reader, window_hidden: !self.live_visible(), open_urls_natively: self.host.open_urls_natively, window_key: self.host.window_key.clone(), window_maximized: self.host.maximized, pointer_mode: self.pointer_mode(), raw_pointer: self.share_raw_pointer(), ..Tx::default() };
        self.refresh_tx_focus(&mut tx);
        if let Some(virtual_selection) = virtual_selection {
            tx.cold_mut().virtual_selection = Some(virtual_selection);
        }
        if let Some((x, y)) = crate::app_drag::is_globally_active().then(|| hooks::paint::app_drag_window_pointer(self)).flatten() {
            tx.cold_mut().app_drag_pointer = Some([x, y]);
        }
        if self.tracing() { tx.cold_mut().trace = Some(crate::el::TraceCalls::default()); }
        tx
    }

    /// A scalar from the actual draw path (e.g. `shell.width`). Values hold until resampled.
    /// Call before the tooling writer records the frame; scene traces sample in `frame`.
    pub fn trace_channel(&mut self, name: &'static str, kind: &'static str, value: f32) {
        self.frame.record_trace_channel(name, kind, value);
        if let Some(trace) = self.scene.trace_mut() { trace.channel(name, kind, value); }
    }

    /// Queues an app marker once for each attached writer. Formatting is skipped when off.
    #[inline]
    pub fn trace_event(&mut self, event: impl std::fmt::Display) {
        self.trace_event_dyn(&event);
    }

    #[doc(hidden)] pub fn trace_event_dyn(&mut self, event: &dyn std::fmt::Display) {
        if self.frame.tracing_channels() { event_log::push(&mut self.events, event.to_string()); }
        if let Some(trace) = self.scene.trace_mut() { trace.event(event); }
    }

    /// Drops this runtime's cached subtrees whose memo id starts with `prefix`, then invalidates.
    #[doc(hidden)] pub fn invalidate_memos_by_prefix(&mut self, prefix: &str) {
        self.commit.evict_memo_prefix(prefix, &mut self.tree, &mut self.scene);
        self.invalidate();
    }
}

struct TxFocusSlot { runtime_id: u64, path: Option<std::rc::Rc<str>>, focused: Option<std::rc::Rc<str>>, link: Option<std::rc::Rc<str>> }
impl TxFocusSlot { const EMPTY: Self = Self { runtime_id: 0, path: None, focused: None, link: None }; }
struct TxFocusCache { slots: [TxFocusSlot; 4], next: usize }

rune_core::tls::thread_local! {
    static TX_FOCUS_CACHE: std::cell::RefCell<TxFocusCache> = const {
        std::cell::RefCell::new(TxFocusCache { slots: [TxFocusSlot::EMPTY; 4], next: 0 })
    };
    static HAS_TX_FOCUS_CACHE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static TX_FOCUS_REST_REGISTERED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn clear_all_tx_focus_cache() {
    HAS_TX_FOCUS_CACHE.try_with(|flag| flag.set(false)).ok();
    TX_FOCUS_CACHE.try_with(|cell| {
        if let Ok(mut cache) = cell.try_borrow_mut() {
            cache.slots = [TxFocusSlot::EMPTY; 4];
            cache.next = 0;
        }
    }).ok();
}

fn clear_tx_focus_cache(runtime_id: u64) {
    if !HAS_TX_FOCUS_CACHE.get() {
        return;
    }
    TX_FOCUS_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        let mut any = false;
        for slot in &mut cache.slots {
            if slot.path.is_some() && slot.runtime_id == runtime_id {
                *slot = TxFocusSlot::EMPTY;
            } else if slot.path.is_some() {
                any = true;
            }
        }
        if !any {
            HAS_TX_FOCUS_CACHE.set(false);
        }
    });
}

fn cached_tx_focus(
    runtime_id: u64,
    path: &str,
    key: &str,
    link: Option<&str>,
) -> (std::rc::Rc<str>, std::rc::Rc<str>, Option<std::rc::Rc<str>>) {
    use std::rc::Rc;
    if !TX_FOCUS_REST_REGISTERED.replace(true) {
        crate::runtime::rest::register_thread_rest_hook(clear_all_tx_focus_cache);
    }
    TX_FOCUS_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        let mut hit_idx = None;
        let mut free_idx = None;
        for (idx, slot) in cache.slots.iter().enumerate() {
            if slot.path.is_some() {
                if slot.runtime_id == runtime_id {
                    hit_idx = Some(idx);
                    break;
                }
            } else if free_idx.is_none() {
                free_idx = Some(idx);
            }
        }
        let idx = hit_idx.or(free_idx).unwrap_or_else(|| {
            let i = cache.next & 3;
            cache.next = (i + 1) & 3;
            i
        });
        let slot = &mut cache.slots[idx];
        if let (Some(prev_path), Some(prev_focused)) = (&slot.path, &slot.focused)
            && prev_path.as_ref() == path
            && prev_focused.as_ref() == key
            && slot.link.as_deref() == link
        {
            return (Rc::clone(prev_focused), Rc::clone(prev_path), slot.link.clone());
        }
        let path_rc = match slot.path.as_ref() {
            Some(prev) if prev.as_ref() == path => Rc::clone(prev),
            _ => Rc::from(path),
        };
        let link_rc = link.map(|id| match slot.link.as_ref() {
            Some(prev) if prev.as_ref() == id => Rc::clone(prev),
            _ if id == path => Rc::clone(&path_rc),
            _ => Rc::from(id),
        });
        let focused_rc = if let Some(l) = link_rc.as_ref() {
            Rc::clone(l)
        } else if key == path {
            Rc::clone(&path_rc)
        } else {
            match slot.focused.as_ref() {
                Some(prev) if prev.as_ref() == key => Rc::clone(prev),
                _ => Rc::from(key),
            }
        };
        slot.runtime_id = runtime_id;
        slot.path = Some(Rc::clone(&path_rc));
        slot.focused = Some(Rc::clone(&focused_rc));
        slot.link = link_rc.clone();
        HAS_TX_FOCUS_CACHE.set(true);
        (focused_rc, path_rc, link_rc)
    })
}
