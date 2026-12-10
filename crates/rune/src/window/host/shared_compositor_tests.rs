//! Deterministic unit, headless, and virtual-desktop tests for `SharedWindowSpec::compositor`
//! and `compose::Frame::window_key` (Fixes #4903).

use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::compose::{Compositor, DeviceKey, Frame};
use crate::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};
use crate::runtime::{Env, Runtime};
use crate::window::host::app::{CompositorFrame, TypedWindowApp, WindowApp};
use crate::{App, AppSpec, Color, Cx, El, SharedWindowSpec, Tx, WindowOptions, el};

const WGPU_BLUE: wgpu::Color = wgpu::Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };
const WGPU_GREEN: wgpu::Color = wgpu::Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };
const WGPU_YELLOW: wgpu::Color = wgpu::Color { r: 1.0, g: 1.0, b: 0.0, a: 1.0 };
const WGPU_WHITE: wgpu::Color = wgpu::Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };

fn unit_view(_: &(), _: &mut Cx<()>) -> El {
    el().size(40.0, 20.0)
}

#[test]
fn shared_window_spec_compositor_is_send_and_wires_typed_window_app_isolation() {
    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
    assert!(std::mem::size_of::<Tx>() <= 400, "Tx must remain <= 400 bytes");

    fn assert_send<T: Send + 'static>(_: T) {}
    fn non_send_view(_: &Rc<Cell<u32>>, _: &mut Cx<Rc<Cell<u32>>>) -> El {
        el().size(40.0, 20.0)
    }

    struct ProbeComp {
        features: wgpu::Features,
        draws_own: bool,
        partial: bool,
        animating: bool,
        releases: Arc<AtomicUsize>,
        drops: Arc<AtomicUsize>,
    }

    impl<S: 'static> Compositor<S> for ProbeComp {
        fn features(&self) -> wgpu::Features { self.features }
        fn render(&mut self, f: &mut Frame<'_, S>) { f.draw_ui(); }
        fn release_gpu(&mut self) { self.releases.fetch_add(1, Ordering::SeqCst); }
        fn animating(&self) -> bool { self.animating }
        fn draws_own(&self) -> bool { self.draws_own }
        fn partial_frames(&self) -> bool { self.partial }
    }

    impl Drop for ProbeComp {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    let make_probe = |features, draws_own, partial, animating| {
        let releases = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        let comp = ProbeComp {
            features,
            draws_own,
            partial,
            animating,
            releases: Arc::clone(&releases),
            drops: Arc::clone(&drops),
        };
        (comp, releases, drops)
    };

    // SharedWindowSpec<S> stays Send even when S is !Send (Rc<Cell<u32>>).
    let (send_comp, _, send_drops) = make_probe(wgpu::Features::empty(), true, false, false);
    let send_spec = SharedWindowSpec::new("non-send", "NonSend", (120.0, 80.0), non_send_view)
        .compositor(send_comp);
    assert_send(send_spec);
    assert_eq!(send_drops.load(Ordering::SeqCst), 1, "dropping unstarted spec must drop compositor");

    // Primary and secondary shared windows keep isolated compositors and GPU release hooks.
    let (prim_comp, prim_rel, prim_drop) = make_probe(wgpu::Features::empty(), true, false, false);
    let (sec_comp, sec_rel, sec_drop) =
        make_probe(wgpu::Features::TIMESTAMP_QUERY, false, true, true);
    let mut app = App::new(AppSpec::new("Main", (120.0, 80.0), || (), unit_view))
        .compositor(prim_comp);
    let _plain_h =
        app.shared_window(SharedWindowSpec::new("plain", "Plain", (80.0, 60.0), unit_view));
    let _sec_h = app.shared_window(
        SharedWindowSpec::new("term-2", "Term 2", (100.0, 60.0), unit_view).compositor(sec_comp),
    );
    let shared_state = Rc::clone(app.shared_state.as_ref().expect("shared_state allocated"));
    let sec_any = app.windows.pop().expect("term-2 spec");
    let plain_any = app.windows.pop().expect("plain spec");
    let (sec_spec, _) = sec_any.into_shared_spec::<()>().ok().unwrap();
    let (plain_spec, _) = plain_any.into_shared_spec::<()>().ok().unwrap();

    let primary = TypedWindowApp::from_app(app, Arc::new(|| {}));
    let plain =
        TypedWindowApp::from_shared_spec(plain_spec, Rc::clone(&shared_state), Arc::new(|| {}));
    let mut secondary =
        TypedWindowApp::from_shared_spec(sec_spec, Rc::clone(&shared_state), Arc::new(|| {}));

    // Unset compositor stays zero-cost with track_marks disabled.
    assert!(!plain.has_compositor());
    assert!(!plain.rt.core().track_marks);
    assert_eq!(plain.compositor_features(), wgpu::Features::empty());
    assert!(!plain.compositor_draws_own());
    assert!(!plain.compositor_partial_frames());
    assert!(!plain.compositor_animating());

    // Attached compositor wires all trait forwarders and enables track_marks.
    assert!(primary.has_compositor());
    assert!(secondary.has_compositor());
    assert!(secondary.rt.core().track_marks);
    assert_eq!(secondary.compositor_features(), wgpu::Features::TIMESTAMP_QUERY);
    assert!(!secondary.compositor_draws_own());
    assert!(secondary.compositor_partial_frames());
    assert!(secondary.compositor_animating());

    // Releasing and dropping the secondary window must not touch the primary compositor.
    secondary.release_compositor_gpu();
    assert_eq!(sec_rel.load(Ordering::SeqCst), 1);
    assert_eq!(prim_rel.load(Ordering::SeqCst), 0);
    drop(secondary);
    assert_eq!(sec_drop.load(Ordering::SeqCst), 1);
    assert_eq!(prim_rel.load(Ordering::SeqCst), 0);
    assert_eq!(prim_drop.load(Ordering::SeqCst), 0);

    // Rejected shared window spec (e.g. duplicate key) drops its compositor cleanly.
    let (rej_comp, rej_rel, rej_drop) = make_probe(wgpu::Features::empty(), true, false, false);
    let rej_spec = SharedWindowSpec::new("dup", "Dup", (80.0, 60.0), unit_view).compositor(rej_comp);
    let rej_any = crate::AnyWindowSpec::shared_secondary(
        rej_spec,
        Rc::clone(&shared_state),
        crate::WindowHandle::new("dup"),
    );
    rej_any.reject("duplicate key".to_owned());
    assert_eq!(rej_rel.load(Ordering::SeqCst), 0);
    assert_eq!(rej_drop.load(Ordering::SeqCst), 1);

    // Android PageEntry::from_shared_spec also takes and drops the compositor cleanly.
    let (and_comp, _, and_drop) = make_probe(wgpu::Features::empty(), true, false, false);
    let and_spec =
        SharedWindowSpec::new("page-2", "Page 2", (80.0, 60.0), unit_view).compositor(and_comp);
    let page = crate::platform::android::stack::PageEntry::from_shared_spec(
        and_spec,
        Rc::clone(&shared_state),
        crate::WindowHandle::new("page-2"),
    );
    assert_eq!(and_drop.load(Ordering::SeqCst), 0);
    drop(page);
    assert_eq!(and_drop.load(Ordering::SeqCst), 1);

    drop(primary);
    assert_eq!(prim_drop.load(Ordering::SeqCst), 1);
}

#[test]
fn shared_window_compositor_renders_effect_slots_and_reports_frame_window_key() {
    const TERM_MARK: u32 = 77;
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let gpu = Arc::new(gpu);

    struct TermState {
        revision: f32,
    }

    fn term_view(s: &TermState, _: &mut Cx<TermState>) -> El {
        el().w_full().h_full().child(
            el().effect(TERM_MARK)
                .effect_data([s.revision, 2.0, 3.0, 1.0])
                .size(40.0, 20.0),
        )
    }

    #[derive(Default)]
    struct Record {
        keys: Mutex<Vec<Option<String>>>,
        device_keys: Mutex<Vec<DeviceKey>>,
        sites: Mutex<Vec<(u32, [f32; 4])>>,
        releases: AtomicUsize,
        drops: AtomicUsize,
    }

    struct SlotRecorder(Arc<Record>);
    impl<S: 'static> Compositor<S> for SlotRecorder {
        fn render(&mut self, f: &mut Frame<'_, S>) {
            self.0.keys.lock().unwrap().push(f.window_key().map(str::to_owned));
            self.0.device_keys.lock().unwrap().push(f.device_key());
            let clear = f.rt.clear_color();
            f.ui.prepare(f.device, f.queue, &mut f.rt.text.atlas, &f.rt.instances, f.size);
            let mut sites = Vec::new();
            f.ui.draw_with(f.encoder, f.target, clear, &mut |_pass, site| {
                sites.push((site.mark, site.data));
            });
            self.0.sites.lock().unwrap().extend(sites);
        }
        fn release_gpu(&mut self) {
            self.0.releases.fetch_add(1, Ordering::SeqCst);
        }
    }
    impl Drop for SlotRecorder {
        fn drop(&mut self) {
            self.0.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    // 1. Standalone Runtime: Frame::window_key mirrors Runtime::window_key (None, then Some).
    let solo_rec = Arc::new(Record::default());
    let mut solo_comp = SlotRecorder(Arc::clone(&solo_rec));
    let mut solo_rt = Runtime::new((), unit_view, (32.0, 32.0), Env::default());
    let mut solo_renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    solo_renderer.attach_gpu(&gpu);
    let solo_target = Offscreen::new(&gpu.device, 32, 32);
    let render_solo = |comp: &mut SlotRecorder, rt: &mut Runtime<()>, r: &mut Renderer| {
        let _ = rt.frame(0.0);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        let _ = crate::frame::compositor::render(
            Some(comp),
            rt,
            CompositorFrame {
                device: &gpu.device,
                queue: &gpu.queue,
                encoder: &mut enc,
                target: &solo_target.view,
                format: OFFSCREEN_FORMAT,
                size: (32, 32),
                dt: 0.0,
                update_ms: 0.0,
                ui: r,
            },
        );
        let _ = r.submit(&gpu.queue, enc);
    };
    render_solo(&mut solo_comp, &mut solo_rt, &mut solo_renderer);
    solo_rt.set_window_key(Some("solo"));
    render_solo(&mut solo_comp, &mut solo_rt, &mut solo_renderer);
    assert_eq!(*solo_rec.keys.lock().unwrap(), vec![None, Some("solo".to_owned())]);

    // 2. Primary + shared secondary windows over the same TermState sharing one Arc<Gpu>.
    let prim_rec = Arc::new(Record::default());
    let sec_rec = Arc::new(Record::default());
    let mut app = App::new(AppSpec::new(
        "Main",
        (64.0, 48.0),
        || TermState { revision: 1.0 },
        term_view,
    ))
    .compositor(SlotRecorder(Arc::clone(&prim_rec)));
    let _h = app.shared_window(
        SharedWindowSpec::new("term-2", "Term 2", (64.0, 48.0), term_view)
            .compositor(SlotRecorder(Arc::clone(&sec_rec))),
    );
    let shared_state = Rc::clone(app.shared_state.as_ref().expect("shared_state allocated"));
    let (sec_spec, _) = app.windows.pop().unwrap().into_shared_spec::<TermState>().ok().unwrap();
    let mut primary = TypedWindowApp::from_app(app, Arc::new(|| {}));
    let mut secondary =
        TypedWindowApp::from_shared_spec(sec_spec, Rc::clone(&shared_state), Arc::new(|| {}));

    let mut prim_renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    prim_renderer.attach_gpu(&gpu);
    let mut sec_renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    sec_renderer.attach_gpu(&gpu);
    let prim_target = Offscreen::new(&gpu.device, 64, 48);
    let sec_target = Offscreen::new(&gpu.device, 64, 48);

    let draw_win = |win: &mut TypedWindowApp<TermState>, r: &mut Renderer, t: &Offscreen| {
        win.with_driver(&mut |core, driver| {
            let _ = core.frame(driver, 0.0);
        });
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        let _ = win.render_compositor(CompositorFrame {
            device: &gpu.device,
            queue: &gpu.queue,
            encoder: &mut enc,
            target: &t.view,
            format: OFFSCREEN_FORMAT,
            size: (64, 48),
            dt: 0.0,
            update_ms: 0.0,
            ui: r,
        });
        let _ = r.submit(&gpu.queue, enc);
    };

    draw_win(&mut primary, &mut prim_renderer, &prim_target);
    draw_win(&mut secondary, &mut sec_renderer, &sec_target);

    assert_eq!(*prim_rec.keys.lock().unwrap(), vec![Some("main".to_owned())]);
    assert_eq!(*sec_rec.keys.lock().unwrap(), vec![Some("term-2".to_owned())]);
    assert_eq!(*prim_rec.sites.lock().unwrap(), vec![(TERM_MARK, [1.0, 2.0, 3.0, 1.0])]);
    assert_eq!(*sec_rec.sites.lock().unwrap(), vec![(TERM_MARK, [1.0, 2.0, 3.0, 1.0])]);
    assert_eq!(
        prim_rec.device_keys.lock().unwrap()[0],
        sec_rec.device_keys.lock().unwrap()[0],
        "shared secondary window must share the app's wgpu device",
    );

    // Mutate shared state in primary; secondary sees the updated effect_data on its next frame.
    primary.rt.update(|s, _| s.revision = 7.0);
    assert!(secondary.sync_shared_state());
    draw_win(&mut secondary, &mut sec_renderer, &sec_target);
    assert_eq!(
        *sec_rec.sites.lock().unwrap(),
        vec![(TERM_MARK, [1.0, 2.0, 3.0, 1.0]), (TERM_MARK, [7.0, 2.0, 3.0, 1.0])],
    );

    // Close secondary: only secondary releases and drops; primary keeps painting on the same Gpu.
    secondary.release_compositor_gpu();
    drop(sec_renderer);
    drop(secondary);
    assert_eq!(sec_rec.releases.load(Ordering::SeqCst), 1);
    assert_eq!(sec_rec.drops.load(Ordering::SeqCst), 1);
    assert_eq!(prim_rec.releases.load(Ordering::SeqCst), 0);
    assert_eq!(prim_rec.drops.load(Ordering::SeqCst), 0);

    draw_win(&mut primary, &mut prim_renderer, &prim_target);
    assert_eq!(
        *prim_rec.sites.lock().unwrap(),
        vec![(TERM_MARK, [1.0, 2.0, 3.0, 1.0]), (TERM_MARK, [7.0, 2.0, 3.0, 1.0])],
    );
    assert_eq!(prim_rec.device_keys.lock().unwrap()[0], prim_rec.device_keys.lock().unwrap()[1]);
}

#[test]
fn shared_window_headless_and_desktop_paint_effect_slots_and_drop_on_close() {
    if !Gpu::test_adapter_available() {
        return;
    }
    let _turn = crate::tooling::headless_run::test_turn();
    const TERM_MARK: u32 = 91;
    const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };

    #[derive(Default)]
    struct PaintLog {
        renders: AtomicUsize,
        slot_hits: AtomicUsize,
        after_peer_drop: AtomicUsize,
        releases: AtomicUsize,
        drops: AtomicUsize,
        keys: Mutex<Vec<Option<String>>>,
        device_key: Mutex<Option<DeviceKey>>,
        last_revision: Mutex<Option<f32>>,
        marks_aligned: Mutex<bool>,
    }

    struct PaintComp {
        color: wgpu::Color,
        log: Arc<PaintLog>,
        watch_closed: Option<Arc<PaintLog>>,
    }

    impl PaintComp {
        fn new(color: wgpu::Color, log: Arc<PaintLog>, watch_closed: Option<Arc<PaintLog>>) -> Self {
            Self { color, log, watch_closed }
        }
    }

    impl<S: 'static> Compositor<S> for PaintComp {
        fn render(&mut self, f: &mut Frame<'_, S>) {
            let key = f.window_key().map(str::to_owned);
            let dev_key = f.device_key();
            let aligned = f.rt.marks.len() == f.rt.instances.len();
            let clear = f.rt.clear_color();
            f.ui.prepare(f.device, f.queue, &mut f.rt.text.atlas, &f.rt.instances, f.size);
            let mut hit_slot = false;
            let mut rev = None;
            f.ui.draw_with(f.encoder, f.target, clear, &mut |_pass, site| {
                if site.mark == TERM_MARK {
                    hit_slot = true;
                    rev = Some(site.data[0]);
                }
            });
            if hit_slot {
                self.log.slot_hits.fetch_add(1, Ordering::SeqCst);
                let _pass = f.encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("shared-window-effect-slot-fill"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: f.target,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(self.color),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
            }
            self.log.renders.fetch_add(1, Ordering::Release);
            if self.watch_closed.as_ref().is_some_and(|w| w.drops.load(Ordering::Acquire) == 1) {
                self.log.after_peer_drop.fetch_add(1, Ordering::SeqCst);
            }
            self.log.keys.lock().unwrap().push(key);
            *self.log.device_key.lock().unwrap() = Some(dev_key);
            *self.log.last_revision.lock().unwrap() = rev;
            *self.log.marks_aligned.lock().unwrap() = aligned;
        }
        fn release_gpu(&mut self) {
            self.log.releases.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl Drop for PaintComp {
        fn drop(&mut self) {
            self.log.drops.fetch_add(1, Ordering::Release);
        }
    }

    #[derive(Default)]
    struct SharedTerm {
        ticks: usize,
        revision: f32,
        term3_pending: Option<Arc<PaintLog>>,
        term3_watch: Option<Arc<PaintLog>>,
        kept_watch: Option<Arc<PaintLog>>,
    }

    fn term_view(s: &SharedTerm, _: &mut Cx<SharedTerm>) -> El {
        el().w_full().h_full().fill(RED).child(
            el().effect(TERM_MARK)
                .effect_data([s.revision, 0.0, 0.0, 1.0])
                .w_full()
                .h_full(),
        )
    }

    fn term3_poll(s: &mut SharedTerm, _t: f64, tx: &mut Tx) -> bool {
        if s.term3_watch.as_ref().is_some_and(|l| l.renders.load(Ordering::Acquire) >= 1) {
            tx.close_window();
        }
        false
    }

    fn kept_poll(s: &mut SharedTerm, _t: f64, tx: &mut Tx) -> bool {
        if s.kept_watch.as_ref().is_some_and(|l| l.renders.load(Ordering::Acquire) >= 1) {
            tx.close_window();
        }
        false
    }

    fn main_poll(s: &mut SharedTerm, _t: f64, tx: &mut Tx) -> bool {
        s.ticks += 1;
        if s.ticks >= 2
            && let Some(log) = s.term3_pending.take()
        {
            s.revision = 42.0;
            s.term3_watch = Some(Arc::clone(&log));
            let spec = SharedWindowSpec::new("term-3", "Term 3", (40.0, 30.0), term_view)
                .options(WindowOptions {
                    borderless: true,
                    position: Some((20, 150)),
                    ..Default::default()
                })
                .poll(term3_poll)
                .compositor(PaintComp::new(WGPU_YELLOW, log, None));
            drop(tx.open_shared_window(spec));
        }
        true
    }

    let dir = std::env::temp_dir().join(format!("rune-shared-comp-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();

    // 1. Headless `--window term-2`: shared window paints its El::effect slot GREEN (not RED).
    let term2_snap = dir.join("term2.png");
    let headless_main_log = Arc::new(PaintLog::default());
    let headless_t2_log = Arc::new(PaintLog::default());
    let mut app = App::new(AppSpec::new("Main", (80.0, 60.0), SharedTerm::default, term_view))
        .compositor(PaintComp::new(WGPU_BLUE, Arc::clone(&headless_main_log), None));
    let _t2 = app.shared_window(
        SharedWindowSpec::new("term-2", "Term 2", (80.0, 60.0), term_view)
            .options(WindowOptions { borderless: true, ..Default::default() })
            .compositor(PaintComp::new(WGPU_GREEN, Arc::clone(&headless_t2_log), None)),
    );
    app.args(
        [
            "--window", "term-2",
            "--at", "0.05",
            "--fps", "30",
            "--scale", "1",
            "--snap", term2_snap.to_str().unwrap(),
        ]
        .map(String::from),
    )
    .try_run()
    .unwrap();

    assert!(headless_t2_log.renders.load(Ordering::Acquire) >= 1);
    assert!(headless_t2_log.slot_hits.load(Ordering::Acquire) >= 1);
    assert!(*headless_t2_log.marks_aligned.lock().unwrap());
    assert!(
        headless_t2_log.keys.lock().unwrap().iter().all(|k| k.as_deref() == Some("term-2")),
        "headless secondary Frame::window_key must be Some(\"term-2\")",
    );
    let px = ::image::open(&term2_snap).unwrap().into_rgba8().get_pixel(40, 30).0;
    assert!(
        px[1] > 240 && px[0] < 15 && px[2] < 15,
        "secondary effect slot must paint green, got {px:?}",
    );

    // 2. Virtual desktop (`--desktop`): primary + startup secondary + dynamic open/close + keep_running.
    let backdrop = dir.join("backdrop.png");
    let desktop_snap = dir.join("desktop.png");
    ::image::RgbaImage::from_pixel(400, 200, ::image::Rgba([0, 0, 0, 255]))
        .save(&backdrop)
        .unwrap();

    let main_log = Arc::new(PaintLog::default());
    let term2_log = Arc::new(PaintLog::default());
    let term3_log = Arc::new(PaintLog::default());
    let kept_log = Arc::new(PaintLog::default());

    let mut spec = AppSpec::new("Main", (120.0, 100.0), SharedTerm::default, term_view);
    spec.poll = Some(main_poll);
    let mut desktop_app = App::new(spec)
        .window_options(WindowOptions {
            borderless: true,
            position: Some((20, 40)),
            ..Default::default()
        })
        .compositor(PaintComp::new(
            WGPU_BLUE,
            Arc::clone(&main_log),
            Some(Arc::clone(&term3_log)),
        ));
    let handle = desktop_app.handle();
    let t3_seed = Arc::clone(&term3_log);
    let kept_seed = Arc::clone(&kept_log);
    handle.update(move |s, _| {
        s.term3_pending = Some(t3_seed);
        s.kept_watch = Some(kept_seed);
    });
    let _t2_h = desktop_app.shared_window(
        SharedWindowSpec::new("term-2", "Term 2", (120.0, 100.0), term_view)
            .options(WindowOptions {
                borderless: true,
                position: Some((220, 40)),
                ..Default::default()
            })
            .compositor(PaintComp::new(
                WGPU_GREEN,
                Arc::clone(&term2_log),
                Some(Arc::clone(&term3_log)),
            )),
    );
    let _kept_h = desktop_app.shared_window(
        SharedWindowSpec::new("kept", "Kept", (40.0, 30.0), term_view)
            .options(WindowOptions {
                borderless: true,
                position: Some((350, 150)),
                ..Default::default()
            })
            .keep_running()
            .poll(kept_poll)
            .compositor(PaintComp::new(WGPU_WHITE, Arc::clone(&kept_log), None)),
    );

    desktop_app
        .args(
            [
                "--desktop", backdrop.to_str().unwrap(),
                "--at", "0.30",
                "--fps", "30",
                "--scale", "1",
                "--snap", desktop_snap.to_str().unwrap(),
            ]
            .map(String::from),
        )
        .try_run()
        .unwrap();

    assert!(main_log.renders.load(Ordering::Acquire) >= 3);
    assert!(term2_log.renders.load(Ordering::Acquire) >= 3);
    assert!(term3_log.renders.load(Ordering::Acquire) >= 1, "dynamic shared window must render");
    assert!(kept_log.renders.load(Ordering::Acquire) >= 1, "keep_running shared window must render");
    assert!(main_log.keys.lock().unwrap().iter().all(|k| k.as_deref() == Some("main")));
    assert!(term2_log.keys.lock().unwrap().iter().all(|k| k.as_deref() == Some("term-2")));
    assert!(term3_log.keys.lock().unwrap().iter().all(|k| k.as_deref() == Some("term-3")));
    assert!(kept_log.keys.lock().unwrap().iter().all(|k| k.as_deref() == Some("kept")));
    assert_eq!(*main_log.last_revision.lock().unwrap(), Some(42.0));
    assert_eq!(*term2_log.last_revision.lock().unwrap(), Some(42.0));
    assert_eq!(*term3_log.last_revision.lock().unwrap(), Some(42.0));

    let main_dev = main_log.device_key.lock().unwrap().expect("main device_key");
    assert_eq!(*term2_log.device_key.lock().unwrap(), Some(main_dev));
    assert_eq!(*term3_log.device_key.lock().unwrap(), Some(main_dev));
    assert_eq!(*kept_log.device_key.lock().unwrap(), Some(main_dev));

    // Ephemeral dynamic shared window released GPU resources and dropped mid-run while peers kept painting.
    assert_eq!(term3_log.releases.load(Ordering::SeqCst), 1);
    assert_eq!(term3_log.drops.load(Ordering::Acquire), 1);
    assert!(main_log.after_peer_drop.load(Ordering::SeqCst) >= 1);
    assert!(term2_log.after_peer_drop.load(Ordering::SeqCst) >= 1);
    // Primary, live secondary, and hidden keep_running secondary never released GPU on term-3 close.
    assert_eq!(main_log.releases.load(Ordering::SeqCst), 0);
    assert_eq!(term2_log.releases.load(Ordering::SeqCst), 0);
    assert_eq!(kept_log.releases.load(Ordering::SeqCst), 0);

    let out = ::image::open(&desktop_snap).unwrap().into_rgba8();
    let px_main = out.get_pixel(80, 90).0;
    let px_term2 = out.get_pixel(280, 90).0;
    assert!(
        px_main[2] > 240 && px_main[0] < 15 && px_main[1] < 15,
        "main slot must paint blue, got {px_main:?}",
    );
    assert!(
        px_term2[1] > 240 && px_term2[0] < 15 && px_term2[2] < 15,
        "term-2 slot must paint green, got {px_term2:?}",
    );

    std::fs::remove_dir_all(&dir).ok();
}
