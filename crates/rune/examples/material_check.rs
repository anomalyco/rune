//! Native material checks against real AppKit (macOS 26+ for glass): a window keeps
//! `presentsWithTransaction` through a resize and drops it once its materials unmount, an
//! inserted material leaves the existing view in place, a prewarmed overlay has its glass
//! before it shows, and a fading-in overlay reads as visible. Prints PASS/FAIL lines and exits
//! nonzero on a failure.

#![allow(unsafe_code)]

#[cfg(not(target_os = "macos"))]
fn main() { eprintln!("macOS only"); }

#[cfg(target_os = "macos")]
fn main() { mac::run(); }

#[cfg(target_os = "macos")]
mod mac {
    use rune_objc::app_kit::{NSApplication, NSView, NSWindow};
    use rune_objc::foundation::{NSArray, NSThread};
    use rune_objc::runtime::class_getName;
    use rune_objc::{AnyObject, BOOL, Class, Retained, from_objc_bool, msg_send};
    use rune::{App, AppHandle, AppSpec, Cx, DisplayTarget, El, KeyPolicy, MacVisualEffectMaterial, MaterialParams,
        OverlayInput, OverlayOptions, OverlayPlacement, OverlaySpec, RunOptions, SystemMaterial, WindowOptions,
        WindowSpec, el};
    use std::sync::Mutex;
    use std::time::Duration;

    const PREWARMED: f64 = 300.0;
    const FADING: f64 = 260.0;
    static FAILED: Mutex<bool> = Mutex::new(false);

    #[derive(Default)]
    struct State {
        glass: bool,
        popover: bool,
        glass_view: usize,
        popover_view: usize,
        popover_mask: usize,
        popover_params: MaterialParams,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let card = |x: f32, m, params| {
            el().absolute(x, 20.0).size(120.0, 80.0).radius(20.0).system_material_with(m, params)
        };
        let mut root = el().w_full().h_full();
        if s.popover { root = root.child(card(20.0, SystemMaterial::Popover, s.popover_params)); }
        if s.glass { root = root.child(card(160.0, SystemMaterial::Glass, MaterialParams::new())); }
        root
    }

    fn overlay_view(_: &(), _: &mut Cx<()>) -> El {
        el().w_full().h_full().child(el().absolute(20.0, 20.0).size(120.0, 80.0).radius(20.0).system_material(SystemMaterial::Glass))
    }

    fn check(name: &str, ok: bool, detail: impl std::fmt::Display) {
        if ok { println!("PASS {name}"); } else { println!("FAIL {name}: {detail}"); *FAILED.lock().unwrap() = true; }
    }

    fn class_name(o: &AnyObject) -> String {
        // SAFETY: `-class` on a live object returns a registered class with a static NUL-terminated name.
        unsafe {
            let c: *const Class = msg_send![o, class];
            std::ffi::CStr::from_ptr(class_getName(c)).to_string_lossy().into_owned()
        }
    }

    /// The overlay panel `width` wide, or else the main window.
    fn window(width: Option<f64>) -> Option<Retained<NSWindow>> {
        if !NSThread::is_main_thread() { return None; }
        // SAFETY: verified above to run on the macOS main thread.
        let windows = unsafe { NSApplication::shared_application() }.windows();
        let wide = |w: &NSWindow, v: f64| (w.frame().size.width - v).abs() < 0.5;
        let pick = |w: &NSWindow| match width {
            Some(width) => wide(w, width) && class_name(w.as_any_object()) == "RuneOverlayPanel",
            None => !wide(w, PREWARMED) && !wide(w, FADING) && w.is_visible(),
        };
        windows.to_vec().into_iter().find_map(|obj| {
            // SAFETY: `NSApplication.windows` contains `NSWindow` instances.
            let w = unsafe { obj.cast::<NSWindow>() };
            pick(&w).then_some(w)
        })
    }

    /// The material views under `window`'s content view: (class, pointer, alpha).
    fn materials(window: &NSWindow) -> Vec<(String, usize, f64)> {
        fn walk(v: &NSView, out: &mut Vec<(String, usize, f64)>) {
            let name = class_name(v.as_any_object());
            if name.contains("GlassEffect") || name.contains("VisualEffect") {
                // SAFETY: `v` is a live `NSView` on the main thread; `alphaValue` returns `CGFloat`.
                let alpha: f64 = unsafe { msg_send![v, alphaValue] };
                out.push((name, v.as_ptr() as usize, alpha));
                return;
            }
            for s in v.subviews().to_vec() {
                // SAFETY: `NSView.subviews` contains `NSView` instances.
                let s = unsafe { s.cast::<NSView>() };
                walk(&s, out);
            }
        }
        let mut out = Vec::new();
        if let Some(v) = window.content_view() { walk(&v, &mut out); }
        out
    }

    fn shown(window: &NSWindow, class: &str) -> Vec<usize> {
        materials(window).into_iter().filter(|m| m.0.contains(class) && m.2 > 0.0).map(|m| m.1).collect()
    }

    /// Currently shown `NSVisualEffectView`s under `window`'s content view as live retained views.
    fn shown_visual_effect_views(window: &NSWindow) -> Vec<Retained<NSView>> {
        fn walk(v: &Retained<NSView>, out: &mut Vec<Retained<NSView>>) {
            let name = class_name(v.as_any_object());
            if name.contains("GlassEffect") {
                return;
            }
            if name.contains("VisualEffect") {
                // SAFETY: `v` is a live `NSView` on the main thread; `alphaValue` returns `CGFloat`.
                let alpha: f64 = unsafe { msg_send![v, alphaValue] };
                if alpha > 0.0 {
                    out.push(Retained::clone(v));
                }
                return;
            }
            for s in v.subviews().to_vec() {
                // SAFETY: `NSView.subviews` contains `NSView` instances.
                let s = unsafe { s.cast::<NSView>() };
                walk(&s, out);
            }
        }
        let mut out = Vec::new();
        if let Some(v) = window.content_view() { walk(&v, &mut out); }
        out
    }

    /// Reads `(material, maskImage ptr, width, height)` from a live `NSVisualEffectView` reference.
    fn visual_effect_props(view: &NSView) -> (isize, usize, f64, f64) {
        // SAFETY: `view` is a live retained `NSVisualEffectView` from `window.content_view()` on the main thread.
        unsafe {
            let mat: isize = msg_send![view, material];
            let mask: *mut AnyObject = msg_send![view, maskImage];
            let frame = view.frame();
            (mat, mask as usize, frame.size.width, frame.size.height)
        }
    }

    /// The Metal layer's `presentsWithTransaction`.
    fn transactions(window: &NSWindow) -> Option<bool> {
        fn find(layer: &AnyObject) -> Option<bool> {
            if class_name(layer).contains("MetalLayer") {
                // SAFETY: `layer` is a live `CAMetalLayer` on the AppKit main thread; `presentsWithTransaction` returns `BOOL`.
                let ok: BOOL = unsafe { msg_send![layer, presentsWithTransaction] };
                return Some(from_objc_bool(ok));
            }
            // SAFETY: `layer` is a live `CALayer` on the AppKit main thread; `sublayers` returns a nullable `+0` `NSArray`.
            let subs: Option<Retained<NSArray>> = unsafe {
                let raw: *mut NSArray = msg_send![layer, sublayers];
                Retained::retain_raw(raw)
            };
            subs?.to_vec().into_iter().find_map(|l| find(&l))
        }
        let layer = window.content_view()?.layer()?;
        find(layer.as_any_object())
    }

    fn occluded(window: &NSWindow) -> bool {
        window.occlusion_state().bits() & 2 == 0
    }

    fn on_main(handle: &AppHandle<State>, f: impl FnOnce(&mut State, &mut rune::Tx) + Send + 'static) {
        let (tx, rx) = std::sync::mpsc::channel();
        handle.update(move |s, t| { f(s, t); tx.send(()).ok(); });
        rx.recv_timeout(Duration::from_secs(5)).ok();
    }

    pub fn run() {
        rune::run_windows_with(RunOptions { accessory: true }, |_| {
            let init = || State { glass: true, ..Default::default() };
            let mut app = App::new(AppSpec::new("Material check", (400.0, 300.0), init, view)).args(vec![]);
            let options = |x: f32, size: (f64, f64), prewarm| OverlayOptions {
                display: DisplayTarget::Primary, input: OverlayInput::None, keys: KeyPolicy::None, prewarm,
                placement: Some(OverlayPlacement::Rect { x, y: 400.0, width: size.0 as f32, height: size.1 as f32 }), ..Default::default()
            };
            let size = |w: f64| (w, 180.0);
            let prewarmed = app.overlay(OverlaySpec::new("Prewarmed", (PREWARMED as f32, 180.0), overlay_view)
                .options(options(500.0, size(PREWARMED), true)), ());
            let fading = app.overlay(OverlaySpec::new("Fading", (FADING as f32, 180.0), overlay_view)
                .options(options(100.0, size(FADING), false)), ());
            let handle = app.handle();
            std::thread::spawn(move || {
                let sleep = |ms| std::thread::sleep(Duration::from_millis(ms));
                sleep(1500);
                on_main(&handle, |s, _| {
                    let w = window(None).expect("main window");
                    let glass = shown(&w, "Glass");
                    check("window shows its glass", glass.len() == 1, format!("{:?}", materials(&w)));
                    check("materials present with transactions", transactions(&w) == Some(true), format!("{:?}", transactions(&w)));
                    s.glass_view = glass.first().copied().unwrap_or(0);
                    let p = window(Some(PREWARMED)).expect("prewarmed overlay");
                    check("a prewarmed overlay has its glass before it shows", shown(&p, "Glass").len() == 1, format!("{:?}", materials(&p)));
                });
                on_main(&handle, |s, _| s.popover = true);
                sleep(500);
                on_main(&handle, |s, _| {
                    let w = window(None).unwrap();
                    let ve = shown(&w, "VisualEffect");
                    check("an inserted popover keeps the glass view", shown(&w, "Glass") == [s.glass_view], format!("{:?} vs {:x}", materials(&w), s.glass_view));
                    check("the inserted popover shows", ve.len() == 1, format!("{:?}", materials(&w)));
                    s.popover_view = ve.first().copied().unwrap_or(0);
                    s.popover_params = MaterialParams::new().macos_material(MacVisualEffectMaterial::HudWindow);
                });
                sleep(300);
                on_main(&handle, |s, _| {
                    let w = window(None).unwrap();
                    let live = shown_visual_effect_views(&w);
                    let ve: Vec<usize> = live.iter().map(|v| &**v as *const NSView as usize).collect();
                    let props = (ve == [s.popover_view]).then(|| visual_effect_props(&live[0]));
                    let ok_mat = props.is_some_and(|(mat, mask, _, _)| mat == MacVisualEffectMaterial::HudWindow.to_raw() && mask == 0);
                    let ok_size = props.is_some_and(|(_, _, fw, fh)| (fw - 120.0).abs() < 0.5 && (fh - 80.0).abs() < 0.5);
                    check("in-place macos_material keeps same NSVisualEffectView", ok_mat, format!("ve={ve:?} expected={:#x} props={props:?}", s.popover_view));
                    check("in-place macos_material keeps frame size", ok_size, format!("{props:?}"));
                    s.popover_params = s.popover_params.fade_x(1.0, 0.0);
                });
                sleep(300);
                on_main(&handle, |s, _| {
                    let w = window(None).unwrap();
                    let live = shown_visual_effect_views(&w);
                    let ve: Vec<usize> = live.iter().map(|v| &**v as *const NSView as usize).collect();
                    let props = (ve == [s.popover_view]).then(|| visual_effect_props(&live[0]));
                    s.popover_mask = props.map_or(0, |(_, mask, _, _)| mask);
                    let ok = props.is_some_and(|(_, mask, fw, fh)| mask != 0 && (fw - 120.0).abs() < 0.5 && (fh - 80.0).abs() < 0.5);
                    check("fade_x sets maskImage in place without resizing", ok, format!("ve={ve:?} expected={:#x} props={props:?}", s.popover_view));
                    s.popover_params = s.popover_params.fade_x(0.2, 0.8);
                });
                sleep(300);
                on_main(&handle, |s, _| {
                    let w = window(None).unwrap();
                    let live = shown_visual_effect_views(&w);
                    let ve: Vec<usize> = live.iter().map(|v| &**v as *const NSView as usize).collect();
                    let props = (ve == [s.popover_view]).then(|| visual_effect_props(&live[0]));
                    let ok = props.is_some_and(|(_, mask, _, _)| mask != 0 && mask != s.popover_mask);
                    check("updating fade_x replaces maskImage in place", ok, format!("ve={ve:?} expected={:#x} props={props:?} prev={:#x}", s.popover_view, s.popover_mask));
                    s.popover_params = s.popover_params.fade_x(1.0, 1.0);
                });
                sleep(300);
                on_main(&handle, |s, _| {
                    let w = window(None).unwrap();
                    let live = shown_visual_effect_views(&w);
                    let ve: Vec<usize> = live.iter().map(|v| &**v as *const NSView as usize).collect();
                    let props = (ve == [s.popover_view]).then(|| visual_effect_props(&live[0]));
                    let ok = props.is_some_and(|(_, mask, _, _)| mask == 0);
                    check("clearing fade_x restores nil maskImage in place", ok, format!("ve={ve:?} expected={:#x} props={props:?}", s.popover_view));
                });
                on_main(&handle, |s, _| (s.popover, s.glass) = (false, false));
                sleep(500);
                on_main(&handle, |_, _| {
                    let w = window(None).unwrap();
                    check("unmounting every material turns transactions off", transactions(&w) == Some(false), format!("{:?}", transactions(&w)));
                    check("and hides the views", materials(&w).iter().all(|m| m.2 == 0.0), format!("{:?}", materials(&w)));
                });
                on_main(&handle, |s, _| s.glass = true);
                sleep(500);
                on_main(&handle, |_, _| {
                    let w = window(None).unwrap();
                    check("a remounted material shows its view again", shown(&w, "Glass").len() == 1, format!("{:?}", materials(&w)));
                    check("and turns transactions back on", transactions(&w) == Some(true), format!("{:?}", transactions(&w)));
                });
                on_main(&handle, |_, tx| tx.resize_window((520.0, 360.0)));
                sleep(80);
                on_main(&handle, |_, _| { let t = transactions(&window(None).unwrap()); check("mid-resize", t == Some(true), format!("{t:?}")); });
                sleep(1200);
                on_main(&handle, |_, _| { let t = transactions(&window(None).unwrap()); check("a landed resize leaves transactions on", t == Some(true), format!("{t:?}")); });
                for (name, overlay, width) in [("fading-in overlay", &fading, FADING), ("fading-in prewarmed overlay", &prewarmed, PREWARMED)] {
                    overlay.fade_in(Duration::from_millis(300));
                    let start = rune::time::now();
                    let mut seen = Vec::new();
                    while start.elapsed() < Duration::from_millis(120) {
                        let (tx, rx) = std::sync::mpsc::channel();
                        handle.update(move |_, _| { tx.send(window(Some(width)).map(|w| occluded(&w))).ok(); });
                        if let Ok(Some(o)) = rx.recv_timeout(Duration::from_secs(1)) { seen.push((start.elapsed().as_millis(), o)); }
                        sleep(4);
                    }
                    check(&format!("a {name} reads as visible"), !seen.is_empty() && seen.iter().all(|s| !s.1), format!("{seen:?}"));
                }
                sleep(500);
                on_main(&handle, |_, _| std::process::exit(i32::from(*FAILED.lock().unwrap())));
            });
            let at = WindowOptions::default().borderless(true).transparent(true).position((200, 200));
            vec![WindowSpec::from_app("check", app).options(at)]
        });
    }
}
