//! Non-generic [`RuntimeCore`] construction, shared by every [`Runtime<S>::with_text`] call.
use super::*;

impl RuntimeCore {
    #[doc(hidden)] pub fn new(viewport: (f32, f32), env: Env, text: TextSystem) -> Self {
        Self::new_inner(viewport, env, text, false)
    }

    /// Creates a standalone headless [`RuntimeCore`] (building a deterministic [`TextSystem`] when
    /// `text` is `None`), installs element hooks, marks layer effects used, and arms the
    /// standalone headless foreground lease.
    #[inline(never)]
    pub(crate) fn new_standalone(viewport: (f32, f32), env: Env, text: Option<TextSystem>) -> Self {
        crate::runtime::host_hooks::ensure_el_hooks();
        let text = text.unwrap_or_else(|| {
            let mut text = TextSystem::default();
            // Standalone runtimes are headless/deterministic like `App::headless_runtime`, so
            // `FontSmoothing::On` does not query macOS `AppleFontSmoothing` (avoiding the
            // `CFPreferences` / `CFBundleGetMainBundle` executable-directory scan in test binaries).
            text.set_respect_user_font_smoothing(false);
            text
        });
        rune_core::render_used::mark_layer_effects();
        let mut core = Self::new(viewport, env, text);
        core.host.foreground_lease.arm();
        core
    }

    /// Creates an isolated scratch runtime for idle-time input warmup: sets `wall_start` so
    /// time-based input paths match live hosts, omits global media `headless_reset()`, and
    /// leaves `HeadlessForegroundLease` unarmed.
    #[doc(hidden)] pub fn new_scratch(viewport: (f32, f32), env: Env, text: TextSystem) -> Self {
        Self::new_inner(viewport, env, text, true)
    }

    fn new_inner(viewport: (f32, f32), env: Env, mut text: TextSystem, scratch: bool) -> Self {
        crate::runtime::host_hooks::ensure_el_hooks();
        if !scratch {
            crate::runtime::host_hooks::install_text_profile_hook();
            crate::runtime::tooling_hooks::perf_warn_warm();
            #[cfg(feature = "media")]
            crate::runtime::host_hooks::media_headless_reset();
        }
        let mut scene = Scene::new();
        scene.set_pixel_scale(env.scale);
        scene.store_mut().set_touch_log_filter(crate::runtime::motion::props::is_spatial_prop);
        scene.set_changed_snapshot_limit(Some(256));
        text.set_platform_scale(env.scale, 1.0);
        let host = window_requests::HostState::new(viewport, &env);
        let mut edit = caret::TextInputState::new();
        if scratch {
            edit.set_preserve_shared_input_pool(true);
        }
        RuntimeCore {
            env,
            viewport,
            t: 0.0,
            clock: 0.0,
            time_scale: 1.0,
            reduced_motion: false,
            track_marks: false,
            animating: false,
            settled: false,
            transparent: false,
            instances: Vec::new(),
            marks: Vec::new(),
            surfaces: Vec::new(),
            tree: types::TreeState::new(),
            hit: hit::HitState::new(),
            motion: tracks::MotionState::new(),
            scroll: requests::ScrollTables::new(),
            paint: paint_state::PaintState::new(),
            scene,
            images: Default::default(),
            text,
            pointer: capture::PointerState::new(),
            kbd: focus_machine::KeyboardState::new(),
            commit: commit::CommitState::new(),
            edit,
            frame: timer_wake::FrameState::new(),
            host,
            ime_area: None,
            copy_request: None,
            shell_request: None,
            quit_consent: None,
            wall_start: scratch.then(crate::time::now),
            events: Vec::new(),
            stats: FrameStats::default(),
            ambient: None,
            double_click_interval: 0.5,
            help_delay: 0.5,
            _core_end: CoreEnd,
        }
    }

    /// Initializes a fresh `RuntimeCore` directly at `dst` inside non-generic code so
    /// `Runtime::<S>::boxed` never passes a ~58 KB `RuntimeCore` value through `S`-generic stack
    /// frames.
    ///
    /// # Safety
    /// `dst` must be valid for writes of `RuntimeCore`, properly aligned, and point to
    /// uninitialized (or previously dropped) storage.
    #[allow(unsafe_code)]
    #[doc(hidden)] pub unsafe fn init_at(dst: *mut Self, viewport: (f32, f32), env: Env, text: TextSystem) {
        // SAFETY: caller guarantees `dst` is valid for writes and properly aligned for `RuntimeCore`.
        unsafe { dst.write(Self::new(viewport, env, text)) };
    }

    #[doc(hidden)] pub fn configure_core(&mut self, core: crate::runtime::api::CoreConfig) {
        let crate::runtime::api::CoreConfig {
            in_window_popup_menus,
            modifier_keys,
            media_keys,
            keymap,
            tab_visits_controls,
            text_drag_and_drop,
            srgb_blend,
            dither,
            font_smoothing,
            text_tuning,
            respect_user_font_smoothing,
            emoji_family,
            script_fallbacks,
            family_features,
            family_size_adjust,
            lazy_pua_fonts,
            max_native_materials,
            blur_policy,
            backdrop_blur_batching,
            virtual_row_cold_budget,
            wheel_glide,
            wheel_curve,
            wheel_line,
            trackpad_scroll_multiplier,
            trackpad_momentum,
            scroll_physics,
            web_trackpad_bounce,
            key_scroll,
            focus_reveal,
            test_id_attribute,
            dev_stats,
            scene_setup,
            recover_panics,
            capture_panic_location,
            strict_keys,
            on_window_pointer,
        } = core;
        self.commit.panic.set_enabled(recover_panics);
        self.commit.panic.set_capture_location(capture_panic_location);
        self.commit.set_strict_keys(strict_keys);
        self.set_in_window_popup_menus(in_window_popup_menus);
        self.set_modifier_keys(modifier_keys);
        self.set_media_keys(media_keys);
        if let Some(km) = keymap { self.set_keymap(km); }
        self.set_tab_visits_controls(tab_visits_controls);
        self.set_text_drag_and_drop(text_drag_and_drop);
        self.set_srgb_blend(srgb_blend);
        self.set_dither(dither);
        self.set_respect_user_font_smoothing(respect_user_font_smoothing);
        self.set_font_smoothing(font_smoothing);
        self.set_text_tuning(text_tuning);
        if let Some(emoji) = emoji_family {
            self.set_emoji_family(Some(&emoji));
        }
        if !script_fallbacks.is_empty() {
            self.set_script_fallback_map(script_fallbacks);
        }
        if !family_features.is_empty() {
            self.set_family_features_map(family_features);
        }
        if !family_size_adjust.is_empty() {
            self.set_family_size_adjust_map(family_size_adjust);
        }
        for batch in lazy_pua_fonts {
            crate::text::register_lazy_pua_fonts(batch);
        }
        self.set_max_native_materials(max_native_materials);
        self.set_blur_policy(blur_policy);
        self.set_backdrop_blur_batching(backdrop_blur_batching);
        self.set_virtual_row_cold_budget(virtual_row_cold_budget.0, virtual_row_cold_budget.1);
        self.set_wheel_glide(wheel_glide);
        self.set_wheel_curve(wheel_curve);
        self.set_wheel_line(wheel_line);
        self.set_trackpad_scroll_multiplier(trackpad_scroll_multiplier);
        if let Some(on) = trackpad_momentum {
            self.set_trackpad_momentum(on);
        }
        self.set_scroll_physics(scroll_physics);
        self.scroll.web_wheel_phase.set_requested(web_trackpad_bounce);
        self.set_key_scroll(key_scroll);
        self.set_focus_reveal(focus_reveal);
        self.host.test_id_attribute = test_id_attribute;
        self.host.set_app_stats(dev_stats);
        if let Some(setup) = scene_setup {
            self.frame.merge_scene_setup(setup);
        }
        self.set_window_pointer_hook(on_window_pointer);
    }

    /// Effective HTML attribute name for `El::test_id` (`App::test_id_attribute`, default `"data-testid"`).
    #[inline]
    #[doc(hidden)] pub fn test_id_attribute(&self) -> &str {
        self.host.test_id_attribute.as_deref().unwrap_or(crate::app::DEFAULT_TEST_ID_ATTRIBUTE)
    }
}
