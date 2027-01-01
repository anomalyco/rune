//! The headless frame loop: builds the window pool, renderer and output sinks, then steps
//! every frame through the script until the run stops.

use super::*;

#[cfg(any(test, feature = "test-hooks"))]
rune_core::tls::thread_local! {
    #[doc(hidden)] pub static HEADLESS_GPU_INITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    #[doc(hidden)] pub static HEADLESS_CPU_INITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    #[doc(hidden)] pub static HEADLESS_RASTER_FRAMES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn note_headless_gpu_init() {
    HEADLESS_GPU_INITS.with(|c| c.set(c.get().saturating_add(1)));
}

#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
#[doc(hidden)] pub fn headless_gpu_init_count() -> usize {
    HEADLESS_GPU_INITS.with(std::cell::Cell::get)
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn note_headless_cpu_init() {
    HEADLESS_CPU_INITS.with(|c| c.set(c.get().saturating_add(1)));
}

#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
#[cfg_attr(not(feature = "cpu-boot"), allow(dead_code))]
#[doc(hidden)] pub fn headless_cpu_init_count() -> usize {
    HEADLESS_CPU_INITS.with(std::cell::Cell::get)
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn note_headless_raster_frame() {
    HEADLESS_RASTER_FRAMES.with(|c| c.set(c.get().saturating_add(1)));
}

#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
#[doc(hidden)] pub fn headless_raster_frame_count() -> usize {
    HEADLESS_RASTER_FRAMES.with(std::cell::Cell::get)
}

/// Whether a headless run is a `--tree`-only structure run that can bypass GPU adapter, device,
/// shader, and offscreen target setup completely.
///
/// Any pixel output flag (`--snap`, `--video`, `--out`, `--strip`, `--first-pixels`,
/// `--cpu-boot`), programmatic sink (`FrameSink`, `GpuFrameSink`), custom compositor, or
/// explicitly provided `App::gpu` still initializes the GPU upfront. Bare `--frames` / `--script`
/// runs without `--tree` also keep GPU initialization upfront so CPU/GPU encode benchmarks stay
/// measured.
#[doc(hidden)] pub fn skip_gpu_upfront(
    args: &Args,
    has_frame_sink: bool,
    has_gpu_sink: bool,
    has_compositor: bool,
    has_initial_gpu: bool,
) -> bool {
    args.tree.is_some()
        && args.snap.is_none()
        && args.video.is_none()
        && args.out.is_none()
        && args.strip.is_none()
        && !args.first_pixels
        && args.cpu_boot.is_none()
        && !has_frame_sink
        && !has_gpu_sink
        && !has_compositor
        && !has_initial_gpu
}

#[inline]
#[doc(hidden)] pub fn run_headless_pool(
    args: Args,
    scale: f32,
    fallback_size: (f32, f32),
    build_initial: impl FnOnce(&Args, f32, bool, HeadlessWake) -> Result<Vec<HostedWindow>, StartError>,
) -> Result<(), StartError> {
    let mut build_initial = Some(build_initial);
    run_headless_pool_dyn(
        args,
        scale,
        fallback_size,
        &mut |args: &Args, scale: f32, dark: bool, wake: HeadlessWake| {
            build_initial
                .take()
                .expect("headless initial builder runs once")(args, scale, dark, wake)
        },
    )
}

#[inline(never)]
fn run_headless_pool_dyn(
    args: Args,
    scale: f32,
    fallback_size: (f32, f32),
    build_initial: &mut dyn FnMut(&Args, f32, bool, HeadlessWake) -> Result<Vec<HostedWindow>, StartError>,
) -> Result<(), StartError> {
    #[cfg(not(target_arch = "wasm32"))]
    super::enter_process_headless_handoff();
    if args.headless_inspect_socket() {
        #[cfg(all(not(target_arch = "wasm32"), any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks")))]
        return inspect::run_dyn(args, scale, build_initial);
        #[cfg(all(not(target_arch = "wasm32"), not(any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))))]
        {
            let _ = (scale, fallback_size, build_initial);
            return Err(StartError::Headless(
                crate::tooling::inspect_socket::TOOLING_DISABLED_ERROR.into(),
            ));
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (scale, fallback_size, build_initial);
            return Err(StartError::Headless(
                crate::tooling::inspect_socket::UNSUPPORTED_PLATFORM_ERROR.into(),
            ));
        }
    }
    let launched = wait_for_profiler();
    #[cfg(all(windows, feature = "frame-profile"))]
    let _ = crate::frame::host_clock::cycles_per_ns();
    crate::tooling::interaction::gate::headless();
    let source = try_read_script(&args).map_err(StartError::Headless)?;
    let script = source.as_ref().map(try_load_script).transpose().map_err(StartError::Headless)?.unwrap_or_default();
    let timeline = Timeline::of(&args, &script).map_err(StartError::Headless)?;
    let dark = args.theme.as_deref() != Some("light");
    if let Some(path) = &args.video {
        let container = crate::tooling::record::Container::of(path).map_err(StartError::Headless)?;
        crate::tooling::record::VideoConfig::from_args(&args, false, Default::default())
            .validate_for(container)
            .map_err(StartError::Headless)?;
    }
    publish_run(&args, &script, &timeline, scale, fallback_size);

    let desktop = try_desktop(&args, source.as_ref()).map_err(StartError::Headless)?;
    let _popup_capture = rune_host::app::headless_run::HeadlessPopupCaptureGuard::enter(args.snap.is_some());
    #[cfg(all(not(target_arch = "wasm32"), feature = "json"))]
    if args.tree.is_some() {
        rune_host::app::headless_run::set_headless_popup_elements_fn(Some(
            crate::tooling::trace::tree::popup_elements_json,
        ));
    }
    let wake = HeadlessWake::default();
    let initial = build_initial(&args, scale, dark, wake.clone())?;
    let state_ms = launched.elapsed().as_secs_f64() * 1000.0;
    let mut pool = WindowPool::new(initial, &args, &desktop, scale, dark, wake.clone())?;
    let runtime_ms = launched.elapsed().as_secs_f64() * 1000.0 - state_ms;

    let mut last_t = 0.0;
    let result = (|| -> Result<(), StartError> {
        let size = pool.capture.map_or(fallback_size, |i| pool.windows[i].size);
        rune_host::app::headless_run::set_headless_popup_viewport(Some((size.0, size.1, scale)));
        if size != fallback_size {
            publish_run(&args, &script, &timeline, scale, size);
        }
        let Timeline { fps, dt, start_frame, frames, snap_frame, ref tree_frames, last_frame } = timeline;
        let pending_sink = pool.take_frame_sink();
        let has_sink = pending_sink.is_some();
        let HeadlessRenderers {
            gpu: gpu_state,
            cpu: cpu_state,
            transparent,
            cpu_first,
            init_ms,
            dims: (wp, hp),
        } = init_headless_renderers(&mut pool, &args, size, scale, has_sink)?;
        let writer = crate::tooling::record::Writer::new((wp, hp));

        #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
        let gate_out = std::env::var_os("RUNE_MOTION_GATE").map(std::path::PathBuf::from);
        #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
        let mut gate = None;
        let (mut reports, trace, limits, has_comp) = if let Some(cap) = pool.capture {
            let w = &mut pool.windows[cap];
            let mut reports = crate::frame::encoded::FrameReports::with_observability(
                w.on_frame_encoded.take(),
                w.observability.wants_stages(),
                w.observability.observation_slot(),
                Some(&w.key),
            );
            reports.set_refresh(Some(fps));
            let trace = args.trace.as_ref().map(|p| -> Result<Box<Trace>, String> {
                let mut trace = Trace::try_open(p, w.size, fps, scale)?;
                trace.all = args.trace_all;
                Ok(Box::new(trace))
            }).transpose().map_err(StartError::Headless)?;
            w.app.rt_mut().frame.enable_trace_channels(trace.is_some());
            w.app.rt_mut().scene.store_mut().audit_retargets(trace.is_some());
            #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
            {
                gate = gate_out.as_ref().map(|_| Box::new(w.app.new_gate(fps)));
            }
            (reports, trace, w.limits, w.app.has_compositor())
        } else {
            let mut reports = crate::frame::encoded::FrameReports::default();
            reports.set_refresh(Some(fps));
            (reports, None, ((0.0, 0.0), None), false)
        };
        let _ = &mut reports;
        let mut bound_capture = pool.capture;

        let crops_px = strip::crops_px(&args.crops, scale, (wp, hp)).map_err(StartError::Headless)?;
        let gap = (4.0 * scale) as u32;
        let wall = crate::time::now();
        let mut next_ev = 0;
        let has_video = args.video.is_some();
        let clip_crop = std::cell::Cell::new(None::<[u32; 4]>);
        let snap_crop = std::cell::Cell::new(None::<[u32; 4]>);
        let cpu_boot = std::cell::RefCell::new(args.cpu_boot.clone().map(|dir| {
            let vendor = gpu_state.as_deref().expect("--cpu-boot requires GPU").gpu.adapter.get_info().vendor;
            crate::render::cpu_boot::tool::Tool::new(dir, args.cpu_boot_threads, vendor)
        }));
        let mut sink = OutputSink {
            args: &args,
            scale,
            start_frame,
            gap,
            writer,
            pending_sink,
            strip: Vec::new(),
            strip_size: None,
            video_size: None,
            crops_px,
            frames_written: 0,
            snap_crop: &snap_crop,
            clip_crop: &clip_crop,
            cpu_boot: &cpu_boot,
        };

        let mut state = HeadlessLoop {
            launched,
            state_ms,
            runtime_ms,
            init_ms,
            args: &args,
            dark,
            scale,
            size,
            wp,
            hp,
            transparent,
            limits,
            has_comp,
            has_video,
            has_sink,
            start_frame,
            frames,
            snap_frame,
            tree_frames: tree_frames.clone(),
            dt, virtual_clock_s: 0.0, shutter_accum: shutter::ShutterAccumulator::new(),
            desktop: &desktop,
            cpu_first,
            gpu: gpu_state,
            cpu: cpu_state,
            target_rendered_frame: None,
            gpu_only_frames: 0,
            reports,
            trace,
            #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
            gate,
            frame_anim: None,
            // As on macOS, a frame change asked for while nothing moves waits a frame to start.
            idle: true,
            early_place: None,
            placed: None,
            wake,
            settle_outcome: None,
            settle_summary: frame::SettleSummary::default(),
            snap_crop: &snap_crop,
            clip_crop: &clip_crop,
            cpu_boot: &cpu_boot,
            crop_locked: false,
            loop_check: crate::tooling::loop_check::Tally::default(),
            cpu_ms: Vec::new(),
            anim_ms: Vec::new(),
            rest_ms: Vec::new(),
            error: None,
            #[cfg(feature = "frame-profile")]
            profile: crate::frame::profile::Log::new(last_frame + 1),
        };

        if script.iter().find(|e| !matches!(e.kind, Kind::Mark(_) | Kind::SelectWindow(_))).is_some_and(|e| e.t <= 1e-9) {
            if let Some(p) = pool.drain_all(&args, &desktop, 0.0, None)? {
                state.early_place = Some(p);
            }
            for w in &mut pool.windows {
                if !w.finished() {
                    w.app.frame(0.0);
                    w.app.open_popup_headless();
                }
            }
            pool.drain_opened(&args, &desktop, Some(0), false)?;
        }

        let mut stop = clip::IdleStop::default();
        let mut last_rendered = 0;
        for k in 0..=last_frame {
            if pool.exited() { break; }
            let real_t = k as f64 * dt;
            #[cfg(not(target_arch = "wasm32"))]
            if args.realtime {
                pool.wait_realtime_frame(&args, &desktop, wall, real_t, k, &mut state.early_place)?;
                if pool.exited() { break; }
            }
            last_t = real_t;
            let mut frame_start = crate::time::now();
            let script_before = next_ev;
            #[cfg(not(target_arch = "wasm32"))]
            let mut script_had_input = false;
            #[cfg(feature = "frame-profile")]
            let events0 = next_ev;
            while next_ev < script.len() && script[next_ev].t <= real_t + 1e-9 {
                let e = &script[next_ev];
                next_ev += 1;
                let is_input = !matches!(e.kind, Kind::Mark(_) | Kind::AwaitKey { .. } | Kind::SelectWindow(_));
                #[cfg(not(target_arch = "wasm32"))]
                if is_input {
                    script_had_input = true;
                }
                #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
                if let Some(g) = state.gate.as_deref_mut() && is_input {
                    g.input("script");
                }
                if let Kind::SelectWindow(key) = &e.kind {
                    pool.select_window(key).map_err(StartError::Headless)?;
                    continue;
                }
                if let Kind::AwaitKey { key, wait_s } = &e.kind {
                    let waited = await_key_in_pool(&mut pool, &state.wake, &args, &desktop, real_t, k, key, *wait_s)?;
                    if pool.exited() { break; }
                    if waited {
                        frame_start = crate::time::now();
                    }
                    continue;
                }
                let (target_idx, (x, y)) = pool.resolve_script_target(e)
                    .map_err(|msg| StartError::Headless(format!("script: {msg}")))?;
                match &e.kind {
                    Kind::Mark(name) if args.realtime => {
                        use std::io::Write as _;
                        println!("rune-mark {name} {}", e.t);
                        std::io::stdout().flush().ok();
                    }
                    Kind::Mark(_) | Kind::SelectWindow(_) | Kind::AwaitKey { .. } => {}
                    Kind::Reopen if !pool.quitting() => {
                        for w in &mut pool.windows {
                            if !w.finished() { w.app.run_reopen(); }
                        }
                    }
                    Kind::Reopen => {}
                    Kind::Power(event) => for w in &mut pool.windows { if !w.finished() { w.app.run_power(*event); } },
                    Kind::ClipboardChange => for w in &mut pool.windows { if !w.finished() { w.app.run_clipboard_change(); } },
                    Kind::Clipboard(content) => crate::tooling::seed_script_clipboard(
                        pool.windows[target_idx].app.rt_mut(),
                        Some(&pool.clipboard),
                        content,
                    ),
                    Kind::CloseRequest if !pool.quitting() => { pool.close_requested_at(target_idx, real_t); }
                    Kind::CloseRequest => {}
                    Kind::QuitRequest(reason) => {
                        pool.handle_quit_request(reason.unwrap_or(crate::QuitReason::User), real_t);
                        if pool.exited() { break; }
                    }
                    Kind::OpenUrl(url) => pool.windows[target_idx].app.run_open_url(url),
                    Kind::OpenFiles(paths) => pool.windows[target_idx].app.run_open_files(paths),
                    Kind::Service { message, input } => pool.windows[target_idx].app.run_service(message, input),
                    Kind::Share(content) => pool.windows[target_idx].app.run_share(content),
                    Kind::Prefer(p) => pool.apply_prefs(LivePrefs::from_prefer(*p)),
                    Kind::TextScale(s) => pool.apply_prefs(LivePrefs::from_text_scale(*s)),
                    Kind::Shortcut(shortcut) => fire_in_pool(&pool, |w| w.shortcuts_core.fire(shortcut))
                        .map_err(|e| script_failed("shortcut", e))?,
                    Kind::Menu(item) => fire_in_pool(&pool, |w| w.menus.fire(item))
                        .map_err(|e| script_failed("menu", e))?,
                    Kind::PopupMenu(picked) => {
                        let i = pool.probe_order().into_iter().find(|&i| pool.windows[i].app.rt().popup_menu().is_some()).unwrap_or(target_idx);
                        pool.windows[i].app.resolve_popup(picked.as_deref())
                            .map_err(|e| script_failed("pop-up menu", e))?;
                    }
                    Kind::FileDialog(path) => {
                        let i = pool.probe_order().into_iter().find(|&i| pool.windows[i].app.rt().file_dialog().is_some()).unwrap_or(target_idx);
                        pool.windows[i].app.rt_mut().resolve_file_dialog(path.clone())
                            .map_err(|e| script_failed("file dialog", e))?;
                    }
                    Kind::FileDialogFiles(paths) => {
                        let i = pool.probe_order().into_iter().find(|&i| pool.windows[i].app.rt().file_dialog().is_some()).unwrap_or(target_idx);
                        pool.windows[i].app.rt_mut().resolve_file_dialog_files(Some(paths.clone()))
                            .map_err(|e| script_failed("file dialog", e))?;
                    }
                    Kind::FileDialogChoice(choice) => {
                        let i = pool.probe_order().into_iter().find(|&i| pool.windows[i].app.rt().file_dialog().is_some()).unwrap_or(target_idx);
                        pool.windows[i].app.rt_mut().resolve_file_dialog_choice(Some(choice.clone()))
                            .map_err(|e| script_failed("file dialog", e))?;
                    }
                    Kind::UserPresence(res) => {
                        let i = pool.probe_order().into_iter().find(|&i| pool.windows[i].app.rt().user_presence().is_some()).unwrap_or(target_idx);
                        pool.windows[i].app.rt_mut().resolve_user_presence(res.clone())
                            .map_err(|e| script_failed("user presence", e))?;
                    }
                    &Kind::Resize(dw, dh) => {
                        let w = &mut pool.windows[target_idx];
                        eased_input::step_resize(w.app.rt_mut(), &mut w.resize_from, (dw, dh), scale);
                        w.size = w.app.rt().window_viewport();
                    }
                    kind => {
                        pool.dispatch_script_input(target_idx, kind, (x, y), e.t);
                    }
                }
                if let Some(g) = state.gpu.as_deref_mut() && let Some((ov, _)) = g.overlay.as_mut() {
                    feed_keycap_overlay(ov, e, x, y);
                } else if let Some(c) = state.cpu.as_deref_mut() && let Some(ov) = c.overlay.as_mut() {
                    feed_keycap_overlay(ov, e, x, y);
                }
                pool.drain_opened(&args, &desktop, Some(k), false)?;
            }

            // Frame 0 has drawn: a window runs `on_ready` after its first frame.
            let mut ran_ready = false;
            for i in 0..pool.windows.len() {
                let ready_now = match pool.windows[i].opened_on_frame {
                    None => k == 1,
                    Some(opened) => k == opened + 1,
                };
                if ready_now && pool.windows[i].on_ready.is_some() {
                    pool.windows[i].run_on_ready();
                    ran_ready = true;
                }
            }
            if ran_ready {
                pool.drain_opened(&args, &desktop, Some(k), false)?;
            }

            let mut requested_place = pool.drain_all(&args, &desktop, real_t, Some(k))?;
            if pool.exited() { break; }
            #[cfg(not(target_arch = "wasm32"))]
            if !script_had_input && pool.run_text_idle_turns(k) {
                frame_start = crate::time::now();
            }
            let mut bg = 0;
            while bg < pool.windows.len() {
                if pool.capture != Some(bg) {
                    let step = if k == 0 || pool.windows[bg].opened_on_frame == Some(k) { 0.0 } else { dt };
                    let quitting = pool.quitting();
                    if pool.windows[bg].step_background(step, real_t, scale, &desktop, quitting) {
                        pool.close_requested_at(bg, real_t);
                    }
                }
                bg += 1;
            }
            if let Some(p) = pool.drain_all(&args, &desktop, real_t, Some(k))? {
                requested_place = Some(p);
            }
            if pool.exited() { break; }

            if let Some(cap) = pool.capture {
                if bound_capture != Some(cap) {
                    rebind_capture_target(
                        &mut state,
                        &mut sink,
                        &mut pool.windows[cap],
                        &args,
                        &script,
                        &timeline,
                        scale,
                        fps,
                        #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
                        gate_out.as_ref(),
                    )
                        .map_err(StartError::Headless)?;
                    bound_capture = Some(cap);
                    rune_host::app::headless_run::set_headless_popup_viewport(Some((state.size.0, state.size.1, scale)));
                } else if pool.windows[cap].size != state.size {
                    resize_capture_target(&mut state, &mut sink, &pool.windows[cap], scale)
                        .map_err(StartError::Headless)?;
                    rune_host::app::headless_run::set_headless_popup_viewport(Some((state.size.0, state.size.1, scale)));
                }
            }

            last_rendered = k;
            if let Some(cap) = pool.capture {
                let win = &mut pool.windows[cap];
                #[cfg(feature = "frame-profile")]
                let (alloc0, commits0, cpu0) = {
                    crate::frame::profile::take();
                    (procwatch::alloc::thread_allocations(), win.app.rt().stats.commits, crate::frame::profile::thread_cpu_mark())
                };
                if !shutter::try_run_shuttered_frame(
                    &mut state, win, &mut sink, k, real_t, fps, frame_start, next_ev != script_before, &mut requested_place,
                    #[cfg(feature = "frame-profile")] (alloc0, commits0, cpu0, next_ev - events0),
                ) {
                    let frame_scope = win.observability.enter_frame(&mut state.reports);
                    let saved_attempt = frame_scope.saved_attempt();
                    let first_frame = k == 0 || win.opened_on_frame == Some(k);
                    let mut deliver = |shot, frame| sink.deliver_frame(shot, frame);
                    let mut host = HeadlessFrame {
                        state: &mut state, app: win.app.as_mut(), shared_core: &win.shared_core,
                        shortcuts: &win.shortcuts, menus: &mut win.menus, deliver: &mut deliver,
                        k, first_frame, real_t, frame_start, script_had_events: next_ev != script_before,
                        requested_place, want_pixels: false, first_pixels: false, encoded_stamp: None,
                        pending_cpu_frame: None, frame_scope,
                        #[cfg(feature = "frame-profile")] fp_alloc0: alloc0,
                        #[cfg(feature = "frame-profile")] fp_commits0: commits0,
                        #[cfg(feature = "frame-profile")] fp_cpu0: cpu0,
                        #[cfg(feature = "frame-profile")] fp_events: next_ev - events0,
                    };
                    crate::frame::host_step::run(&mut host);
                    state.reports.end_attempt(saved_attempt);
                }
                if let Some(err) = state.error.take() { return Err(StartError::Headless(err)); }
                win.limits = state.limits;
                win.frame_anim = state.frame_anim;
                win.idle = state.idle;
                win.placed.clone_from(&state.placed);
                if pool.windows[cap].app.rt_mut().take_user_close_request() && !pool.quitting() {
                    pool.close_requested_at(cap, real_t);
                }
                if let Some(p) = pool.drain_all(&args, &desktop, real_t, Some(k))? {
                    state.early_place = Some(p);
                }
                if pool.exited() { break; }
                // Catch up any visible non-capture window dirtied by the capture window mutating shared `S`.
                for _ in 0..4 {
                    let mut stepped = false;
                    let mut bg = 0;
                    while bg < pool.windows.len() {
                        if pool.capture != Some(bg)
                            && !pool.windows[bg].finished()
                            && pool.windows[bg].visible()
                            && pool.windows[bg].app.rt().needs_commit()
                        {
                            let quitting = pool.quitting();
                            if pool.windows[bg].step_background(0.0, real_t, scale, &desktop, quitting) {
                                pool.close_requested_at(bg, real_t);
                            }
                            stepped = true;
                        }
                        bg += 1;
                    }
                    if !stepped {
                        break;
                    }
                    if let Some(p) = pool.drain_all(&args, &desktop, real_t, Some(k))? {
                        state.early_place = Some(p);
                    }
                    if pool.exited() { break; }
                }
                if pool.exited() { break; }
            } else if (k == snap_frame && (args.snap.is_some() || args.tree.is_some()))
                || tree_frames.iter().any(|&(f, _)| f == k)
            {
                return Err(StartError::Headless(pool.missing_window_error()));
            }
            let idle = !pool.cleanup_waiting() && pool.capture.is_some()
                && !rune_host::app::headless_run::has_pending_headless_popup_inputs()
                && pool.windows.iter().filter(|w| !w.finished()).all(clip::window_idle);
            let can_stop = stop.frame(k, dt, idle, next_ev == script.len(), args.until_idle);
            // Explicit snapshots/tree checkpoints are obligations even if motion already stopped.
            let checkpoints_done = (args.at.is_none() && args.at_mark.is_none() || k >= snap_frame)
                && tree_frames.iter().all(|&(f, _)| k >= f);
            #[cfg(not(target_arch = "wasm32"))]
            if k == 0 {
                super::signal_process_headless_ready();
            }
            if can_stop && k >= start_frame && checkpoints_done { break; }
        }

        if pool.capture.is_none() {
            return Err(StartError::Headless(pool.missing_window_error()));
        }

        clip::finish_snapshot(&mut state, &mut pool, last_rendered).map_err(StartError::Headless)?;
        state.finish_readbacks(&mut sink).map_err(StartError::Headless)?;
        if let Some(g) = state.gpu.as_deref_mut()
            && let Some(driver) = g.gpu_sink.take()
        {
            driver.finish_all(&g.gpu.device).map_err(StartError::Headless)?;
        }
        for w in &mut pool.windows { w.app.rt_mut().interaction_flush(); }
        let written = sink.frames_written + state.gpu_only_frames;
        let video_started = sink.writer.has_video();
        if let Some(video) = sink.writer.finish().map_err(StartError::Headless)? {
            eprintln!("rune: wrote {} ({written} frames at {fps} fps)", video.display());
        }
        if args.video.is_some() && !video_started {
            return Err(StartError::Headless("--video captured no frames; check --start, --frames and the capture window's lifetime".into()));
        }
        if let Some(g) = state.gpu.as_deref() {
            rune_gpu::health::poll(&g.gpu.device, rune_gpu::PollType::wait_indefinitely()).ok();
        }

        let pixel_size = clip_crop.get().map(|r| (r[2], r[3])).or(sink.video_size).or(sink.strip_size).unwrap_or((state.wp, state.hp));
        if let Some(p) = &args.strip {
            write_strip(p, &sink.strip, sink.strip_size.unwrap_or(pixel_size), &sink.crops_px, gap, args.cols).map_err(StartError::Headless)?;
        }
        clip::write(&args, &state, &script[..next_ev], pixel_size, written, stop.idle_at()).map_err(StartError::Headless)?;
        #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
        if let (Some(mut g), Some(p)) = (state.gate.take(), &gate_out) {
            record_gate_timing(&mut g.rec, &state.cpu_ms)?;
            crate::motion_gate::evidence("", &g.rec, Some(p.display().to_string()));
            // One growing buffer: each finding is written in place, not formatted into its own `String`.
            let mut text = String::new();
            for f in crate::motion_gate::check(&g.rec) {
                std::fmt::Write::write_fmt(&mut text, format_args!("{f}\n")).ok();
            }
            std::fs::write(p, text).map_err(|e| StartError::Headless(format!("{}: {e}", p.display())))?;
        }

        report_run_summary(&mut state, &mut pool, fps, frames, last_rendered, wall).map_err(StartError::CheckFailed)
    })();
    pool.shutdown_for_exit(&args, &desktop, last_t);
    result
}

/// Use the same elapsed UI samples as the headless report, before trace and
/// motion analysis. Profile and shuttered captures both contribute one per tick.
#[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
#[doc(hidden)] pub fn record_gate_timing(rec: &mut crate::motion_gate::Recording, elapsed: &[f64]) -> Result<(), StartError> {
    if elapsed.len() != rec.frames {
        return Err(StartError::Headless(format!(
            "motion gate: {} timings for {} frames", elapsed.len(), rec.frames,
        )));
    }
    rec.frame_cpu_ms = elapsed.iter().map(|&ms| ms as f32).collect();
    if let Some(s) = rune_core::env::var("MOTION_GATE_BUDGET_MS") {
        let ms = s.parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0)
            .ok_or_else(|| StartError::Headless("MOTION_GATE_BUDGET_MS expects positive milliseconds".into()))?;
        rec.require_frame_budget(ms);
    }
    if let Some(s) = rune_core::env::var("MOTION_GATE_DRAIN") {
        let (start, ticks) = s.split_once(':')
            .and_then(|(a, b)| Some((a.parse::<usize>().ok()?, b.parse::<usize>().ok()?)))
            .filter(|&(_, ticks)| ticks > 0)
            .ok_or_else(|| StartError::Headless("MOTION_GATE_DRAIN expects start_frame:positive_ticks".into()))?;
        rec.semantic_end = Some(start);
        rec.drain_ticks = ticks;
    }
    Ok(())
}

#[doc(hidden)] pub struct HeadlessRenderers {
    #[doc(hidden)] pub gpu: Option<Box<frame::HeadlessGpu>>,
    #[doc(hidden)] pub cpu: Option<Box<frame::HeadlessCpu>>,
    #[doc(hidden)] pub transparent: bool,
    #[doc(hidden)] pub cpu_first: crate::CpuFirst,
    #[doc(hidden)] pub init_ms: f64,
    #[doc(hidden)] pub dims: (u32, u32),
}

/// Outlined renderer initialization so GPU/CPU setup temporaries never sit on
/// `run_headless_pool`'s live loop stack frame in debug builds.
#[inline(never)]
#[doc(hidden)] pub fn init_headless_renderers(
    pool: &mut WindowPool,
    args: &Args,
    size: (f32, f32),
    scale: f32,
    has_sink: bool,
) -> Result<HeadlessRenderers, StartError> {
    let features = pool.compositor_features();
    let gpu_sink = pool.take_gpu_frame_sink()
        .map(|s| gpu_sink::GpuSinkDriver::try_new(s, crate::tooling::record::DEPTH))
        .transpose().map_err(StartError::Headless)?;
    let initial_gpu = pool.take_initial_gpu();
    let has_any_comp = pool.windows.iter().any(|w| w.app.has_compositor());
    let has_gpu_only_comp = pool
        .windows
        .iter()
        .any(|w| w.app.has_compositor() && !w.app.compositor_supports_cpu());
    let cap_win = pool.capture.map(|i| &pool.windows[i]);
    let transparent = cap_win.is_some_and(|w| w.transparent);
    let rt_srgb_blend = cap_win.is_none_or(|w| w.app.rt().srgb_blend());
    let cpu_first = cap_win
        .or_else(|| pool.windows.first())
        .map_or(crate::CpuFirst::Auto, HostedWindow::effective_cpu_first);
    let is_hdr = gpu_sink.as_ref().is_some_and(|d| {
        d.encode().is_hdr()
            || d.requested_format().is_some_and(crate::tooling::record::is_high_depth_format)
    });
    let cpu_eligible = cfg!(feature = "cpu-boot")
        && frame::headless_cpu_eligible(
            has_gpu_only_comp,
            gpu_sink.is_some(),
            initial_gpu.is_some(),
            args.cpu_boot.is_some(),
            is_hdr,
        );

    let (gpu, cpu, init_ms, dims) = if skip_gpu_upfront(
        args,
        has_sink,
        gpu_sink.is_some(),
        has_any_comp,
        initial_gpu.is_some(),
    ) {
        crate::render::discard_prewarm();
        (None, None, 0.0, dims_px(size, scale))
    } else if cpu_eligible && cpu_first == crate::CpuFirst::Only {
        crate::render::discard_prewarm();
        let t0 = crate::time::now();
        let (cpu_state, dims) = frame::HeadlessCpu::try_new(size, scale, args)
            .map_err(StartError::Headless)?;
        if let Some(cap) = pool.capture {
            cpu_state.attach_runtime(pool.windows[cap].app.rt_mut());
        }
        (None, Some(cpu_state), t0.elapsed().as_secs_f64() * 1000.0, dims)
    } else {
        let t0 = crate::time::now();
        let allow_fallback_to_cpu = cpu_eligible && cpu_first != crate::CpuFirst::Off;
        let allow_software_gl = frame::allow_headless_software_gl(allow_fallback_to_cpu);
        match frame::HeadlessGpu::try_new_with_policy(
            initial_gpu,
            features,
            gpu_sink,
            rt_srgb_blend,
            size,
            scale,
            transparent,
            args,
            allow_software_gl,
        ) {
            Ok((gpu_state, srgb_blend, dims)) => {
                if let Some(cap) = pool.capture {
                    let rt = pool.windows[cap].app.rt_mut();
                    gpu_state.publish_runtime_adapter(rt);
                    rt.set_srgb_blend(srgb_blend);
                    gpu_state.renderer.attach_text(&mut rt.text.atlas);
                }
                (Some(gpu_state), None, t0.elapsed().as_secs_f64() * 1000.0, dims)
            }
            Err(frame::HeadlessGpuInitError::NoAdapter(gpu_err))
                if allow_fallback_to_cpu && !allow_software_gl =>
            {
                let (cpu_state, dims) = frame::HeadlessCpu::try_new(size, scale, args)
                    .map_err(StartError::Headless)?;
                frame::report_headless_cpu_fallback(&gpu_err);
                if let Some(cap) = pool.capture {
                    cpu_state.attach_runtime(pool.windows[cap].app.rt_mut());
                }
                (None, Some(cpu_state), t0.elapsed().as_secs_f64() * 1000.0, dims)
            }
            Err(gpu_err) => return Err(StartError::Headless(gpu_err.into_message())),
        }
    };

    Ok(HeadlessRenderers { gpu, cpu, transparent, cpu_first, init_ms, dims })
}

#[cold]
#[inline(never)]
#[doc(hidden)] pub fn script_failed(what: &str, e: impl std::fmt::Display) -> StartError {
    StartError::Headless(format!("script {what}: {e}"))
}
