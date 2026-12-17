use super::composite::{MAX_BACKDROP, fit_backdrop, pixels};
use super::*;
use crate::time::Instant;

#[test]
fn backdrop_is_cropped_to_the_output_aspect_then_scaled() {
    let dir = std::env::temp_dir().join(format!("rune-backdrop-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // Red, green and blue thirds side by side: a square output keeps the green middle.
    let wide = dir.join("wide.png");
    crate::tooling::test_png::RgbaImage::from_fn(300, 100, |x, _| [if x < 100 { 255 } else { 0 }, if (100..200).contains(&x) { 255 } else { 0 }, if x >= 200 { 255 } else { 0 }, 255])
        .save(&wide).unwrap();
    let px = fit_backdrop(&wide, (50, 50)).unwrap();
    assert_eq!(px.len(), 50 * 50 * 4);
    assert!(px.chunks(4).all(|p| p[1] > 200 && p[0] < 40 && p[2] < 40), "only the centre survives");
    assert_eq!(fit_backdrop(&wide, (300, 100)).unwrap()[..4], [255, 0, 0, 255], "same size: pixels as they are");

    let huge = dir.join("huge.png");
    crate::tooling::test_png::save_gray8(&huge, MAX_BACKDROP + 1, 1, &vec![0u8; (MAX_BACKDROP + 1) as usize]).unwrap();
    let error = fit_backdrop(&huge, (10, 10)).unwrap_err();
    assert!(error.contains("16385x1"), "refused before decoding: {error}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn translucent_backdrop_premultiplies_in_linear_light() {
    let dir = std::env::temp_dir().join(format!("rune-backdrop-alpha-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("alpha.png");
    let pixels_in = [
        [255u8, 255, 255, 128], // 50% white -> srgb_encode(1.0 * 128/255) = 188
        [188, 188, 188, 128],   // 50% of ~0.5 linear -> srgb_encode(0.5 * 0.5) = 137
        [12, 34, 56, 255],      // opaque: unchanged
        [255, 0, 0, 0],         // transparent: black
    ];
    crate::tooling::test_png::RgbaImage::from_fn(4, 1, |x, _| pixels_in[x as usize])
        .save(&path).unwrap();
    let px = fit_backdrop(&path, (4, 1)).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(&px[0..4], &[188, 188, 188, 255], "half white over black in linear light");
    assert!((px[4] as i32 - 137).abs() <= 1 && px[4] == px[5] && px[5] == px[6] && px[7] == 255, "half mid-grey: {:?}", &px[4..8]);
    assert_eq!(&px[8..12], &[12, 34, 56, 255], "opaque pixel stays exact");
    assert_eq!(&px[12..16], &[0, 0, 0, 255], "transparent pixel becomes black");
}

/// Each window of a headless multi-window run takes its own Tab opt-in and titlebar inset,
/// and a borderless window has no traffic lights to inset for.
#[test]
fn each_window_takes_its_tab_opt_in_and_titlebar_inset() {
    use crate::{AppSpec, Cx, El, Key, KeyEvent, col, el, row};
    use crate::WindowSpec;
    fn view(_: &(), cx: &mut Cx<()>) -> El {
        col().size(300.0, 100.0)
            .child(row().child(el().key("inset").size(cx.titlebar_inset().max(1.0), 10.0)))
            .child(el().key("button").size(30.0, 30.0).focusable(true).role("button"))
    }
    let window = |tab: bool, borderless: bool| {
        let spec = WindowSpec::new("w", AppSpec::new("W", (300.0, 100.0), || (), view)).tab_visits_controls(tab);
        let spec = WindowSpec { options: { let mut __o: crate::WindowOptions = Default::default(); __o.borderless = borderless; __o }, ..spec };
        let mut w = Window::new(spec, None, &Args::default(), true, true, 1.0);
        let rt = w.rt_mut::<()>();
        rt.frame(0.0);
        rt.set_full_keyboard_access(false);
        rt.key(KeyEvent { key: Key::Tab, mods: Default::default() });
        rt.frame(0.1);
        let focused = rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key);
        (focused, rt.presented("inset").unwrap().0[2])
    };
    assert_eq!(window(true, false), (Some("button".into()), 67.0));
    assert_eq!(window(false, false).0, None, "keyboard navigation off skips buttons");
    assert_eq!(window(true, true).1, 1.0, "borderless: no inset");
}

type Log = std::rc::Rc<std::cell::RefCell<Vec<(usize, String)>>>;

/// A window that only has a frame and visibility, and logs the pointer input it gets.
struct Fake { i: usize, frame: [f32; 4], visible: bool, log: Log }

impl Member for Fake {
    fn key(&self) -> &str { "fake" }
    fn frame(&self) -> [f32; 4] { self.frame }
    fn visible(&self) -> bool { self.visible }
    fn click_through(&self) -> bool { false }
    fn on_top(&self) -> bool { false }
    fn radius(&self) -> f32 { 0.0 }
    fn shadow(&self) -> bool { false }
    fn features(&self) -> rune_gpu::Features { rune_gpu::Features::empty() }
    fn start(&mut self, _: &VirtualDesktop) {}
    fn trace_on(&mut self) {}
    fn drain(&mut self, _: &VirtualDesktop, _: f64) -> Changes { Changes::default() }
    fn pending(&self) -> bool { false }
    fn stale(&self) -> bool { false }
    fn advance(&mut self, _: f64) {}
    fn focus(&mut self, _: bool) {}
    fn resize_by(&mut self, _: f32, _: f32) {}
    fn input(&mut self, kind: &Kind, _: (f32, f32)) { self.log.borrow_mut().push((self.i, format!("{kind:?}"))); }
    fn leave(&mut self) { self.log.borrow_mut().push((self.i, "Leave".into())); }
    fn find(&self, _: &str) -> Option<(f32, f32)> { None }
    fn pointer(&self) -> Option<(f32, f32)> { None }
    fn shortcut(&self, _: &crate::Shortcut) -> Result<(), crate::ShortcutError> { Ok(()) }
    fn reopen_candidate(&self) -> crate::platform::reopen::Candidate { unimplemented!() }
    fn reopen_hook(&mut self, _: bool) -> bool { false }
    fn reopen(&mut self) -> Changes { Changes::default() }
    fn menu(&self, _: &str) -> Result<(), crate::MenuError> { Ok(()) }
    fn popup_open(&self) -> bool { false }
    fn resolve_popup(&mut self, _: Option<&str>) -> Result<(), crate::PopupMenuError> { Ok(()) }
    fn file_dialog_open(&self) -> bool { false }
    fn resolve_file_dialog(&mut self, _: Option<std::path::PathBuf>) -> Result<(), crate::FileDialogError> { Ok(()) }
    fn resolve_file_dialog_files(&mut self, _: Option<Vec<std::path::PathBuf>>) -> Result<(), crate::FileDialogError> { Ok(()) }
    fn resolve_file_dialog_choice(&mut self, _: Option<crate::FileDialogChoice>) -> Result<(), crate::FileDialogError> { Ok(()) }
    fn user_presence_open(&self) -> bool { false }
    fn resolve_user_presence(&mut self, _: crate::UserPresenceResult) -> Result<(), crate::UserPresenceError> { Ok(()) }
    fn render(&mut self, _: &Gpu, _: &Slot, _: (u32, u32), _: f64, _: f64, _: Instant) -> Result<(), String> { Ok(()) }
    fn flush_interaction(&mut self) {}
    fn backdrop_dark(&self) -> Option<bool> { None }
    fn tree(&self, _: f64) -> rune_json::Value { rune_json::Value::Null }
    fn trace(&mut self, _: &mut Trace, _: f64, _: f64) {}
    fn summary(&mut self, _: &rune_gpu::Device) -> Option<String> { None }
}

/// Two 100-point windows side by side, the right one in front.
fn two_windows() -> (Desk, Log) {
    let log = Log::default();
    let members: Vec<Box<dyn Member>> = (0..2)
        .map(|i| Box::new(Fake { i, frame: [i as f32 * 100.0, 0.0, 100.0, 100.0], visible: true, log: log.clone() }) as Box<dyn Member>)
        .collect();
    let desk = Desk {
        members, opened_on_frame: vec![None; 2], z: vec![0, 1], focus: Focus::of(Some(1), true),
        pointer: Pointer::Out, files: Files::None, origin: (0.0, 0.0), scale: 1.0, clipboard: rune_transfer::clipboard::memory(), script_prefs: Default::default(),
    };
    (desk, log)
}

fn hide(desk: &mut Desk, i: usize) {
    let fake = Fake { i, frame: desk.members[i].frame(), visible: false, log: Log::default() };
    desk.members[i] = Box::new(fake);
}

/// A press holds the pointer until it lifts; a window that hides meanwhile lets go of it even
/// when it no longer had the keyboard, so the pointer goes to the window under it again.
#[test]
fn a_hidden_window_lets_go_of_a_captured_pointer() {
    let (mut desk, log) = two_windows();
    desk.pointer_input(&Kind::Down, (150.0, 50.0));
    assert_eq!(desk.pointer, Pointer::Pressed(1));
    desk.pointer_input(&Kind::Move, (50.0, 50.0));
    assert_eq!(log.borrow().last(), Some(&(1, "Move".into())), "a drag stays with the window it pressed");
    // Another window takes the keyboard, then the pressed one hides.
    desk.focus(Some(0), true);
    hide(&mut desk, 1);
    desk.settle_key();
    assert_eq!(desk.pointer, Pointer::Out);
    desk.pointer_input(&Kind::Move, (50.0, 50.0));
    assert_eq!(log.borrow().last(), Some(&(0, "Move".into())), "the window under the pointer gets it");
    assert_eq!(desk.pointer, Pointer::Over(0));
}

#[test]
fn a_release_keeps_the_pointer_over_the_window_it_pressed() {
    let (mut desk, log) = two_windows();
    desk.pointer_input(&Kind::Move, (50.0, 50.0));
    desk.pointer_input(&Kind::Down, (50.0, 50.0));
    assert_eq!((desk.pointer, desk.focus.key()), (Pointer::Pressed(0), Some(0)), "a press takes the keyboard");
    desk.pointer_input(&Kind::Up, (150.0, 50.0));
    assert_eq!(desk.pointer, Pointer::Over(0), "until the pointer next moves");
    desk.pointer_input(&Kind::Move, (150.0, 50.0));
    assert_eq!(desk.pointer, Pointer::Over(1));
    let log = log.borrow();
    assert_eq!(log[log.len() - 2..], [(0, "Leave".into()), (1, "Move".into())]);
}

#[test]
fn a_click_on_the_backdrop_deactivates_the_app_but_keeps_its_key_window() {
    let (mut desk, _) = two_windows();
    desk.pointer_input(&Kind::Down, (150.0, 50.0));
    assert_eq!(desk.focus.focused(), Some(1));
    desk.pointer_input(&Kind::Down, (500.0, 500.0));
    assert_eq!(desk.pointer, Pointer::Out, "the backdrop takes the press");
    assert_eq!((desk.focus.key(), desk.focus.focused()), (Some(1), None), "no focus while the app is behind");
    desk.set_active(true);
    assert_eq!(desk.focus.focused(), Some(1), "the window it comes back with has focus again");
}

#[test]
fn output_pixels_fit_a_texture() {
    assert_eq!(pixels((1512.0, 982.0), 2.0, 8192), Some((3024, 1964)));
    assert_eq!(pixels((0.2, 10.0), 2.0, 8192), None, "under a pixel");
    assert_eq!(pixels((5000.0, 10.0), 2.0, 8192), None, "over the GPU's limit");
    assert_eq!(pixels((f32::NAN, 10.0), 2.0, 8192), None);
    assert_eq!(pixels((10.0, 10.0), f32::INFINITY, 8192), None);
}

/// A window closed for good runs no more close hooks, even when its own `on_close` asks to
/// close again.
#[test]
fn a_finished_window_runs_its_close_hook_once() {
    use crate::{App, AppSpec, El, Tx, WindowSpec, el};
    fn close(closes: &mut u32, tx: &mut Tx) { *closes += 1; tx.close_window(); }
    let app = App::new(AppSpec::new("W", (100.0, 100.0), || 0u32, |_: &u32, _: &mut crate::Cx<u32>| -> El { el() })).on_close(close);
    let mut w = Window::new(WindowSpec::from_app("w", app), None, &Args::default(), true, true, 1.0);
    let desktop = VirtualDesktop::from_script(None, 2.0).unwrap();
    w.rt_mut::<u32>().update(|_, tx| tx.close_window());
    w.drain(&desktop, 0.0);
    assert_eq!(w.rt_mut::<u32>().state, 1);
    assert!(!w.visible() && !w.reopen_candidate().reopenable);
}

#[test]
fn virtual_desktop_window_scales_input_by_zoom_and_releases_keys_on_hide() {
    use crate::{App, AppSpec, El, PhysicalInput, WindowSpec, el};
    #[derive(Default)]
    struct S { wheel_dy: Vec<f32>, focus_lost: u32 }
    fn view(_: &S, cx: &mut crate::Cx<S>) -> El {
        cx.zoom(2.0);
        el().key("root").size(200.0, 100.0).focusable(true)
            .child(
                el().key("btn")
                    .absolute(20.0, 10.0)
                    .size(40.0, 20.0)
                    .hit()
                    .on_wheel(|s: &mut S, ev, _| { s.wheel_dy.push(ev.dy); true }),
            )
            .on_physical_input(|s: &mut S, ev, _| {
                if matches!(ev, PhysicalInput::FocusLost) { s.focus_lost += 1; }
                true
            })
    }
    let app = App::new(AppSpec::new("Z", (200.0, 100.0), S::default, view)).keep_running();
    let mut w = Window::new(WindowSpec::from_app("z", app), None, &Args::default(), true, true, 1.0);
    let desktop = VirtualDesktop::from_script(None, 1.0).unwrap();
    w.start(&desktop);
    w.advance(0.0);
    w.rt_mut::<S>().update(|_, tx| tx.focus("root", false));
    w.advance(0.0);

    // Element at view (20..60, 10..30) -> centre at view (40, 20) -> window (80, 40) at 2x zoom.
    assert_eq!(w.find("btn"), Some((80.0, 40.0)), "find reports window points, scaled by zoom");

    // Pointer move and wheel arrive in window points; runtime must receive view points and zoomed delta.
    w.input(&Kind::Move, (80.0, 40.0));
    assert_eq!(w.rt_mut::<S>().pointer(), Some((40.0, 20.0)), "pointer in view points");
    assert_eq!(w.pointer(), Some((80.0, 40.0)), "Window::pointer reports window points");
    w.input(&Kind::Wheel(0.0, -40.0), (80.0, 40.0));
    w.advance(0.0);
    assert_eq!(w.rt_mut::<S>().state.wheel_dy, [-20.0], "wheel delta divides by zoom like window and headless hosts");

    // Hiding releases keys via FocusLost, matching window/host::wind_down.
    w.focus(true);
    w.advance(0.0);
    w.rt_mut::<S>().update(|_, tx| tx.close_window());
    w.drain(&desktop, 0.0);
    w.advance(0.0);
    assert_eq!(w.rt_mut::<S>().state.focus_lost, 1, "hiding a virtual desktop window must emit keys_lost");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn uniform_layout_matches_wgsl() {
    use std::mem::{offset_of, size_of};
    use rune_wgsl::{parse_and_validate, struct_layout};
    use super::composite::{SHADER, Uniform};

    let module = parse_and_validate(SHADER).unwrap_or_else(|e| panic!("virtual_desktop: {e}"));
    let layout = struct_layout(&module, "W").expect("WGSL struct W not found");
    assert_eq!(layout.size as usize, size_of::<Uniform>(), "W size");
    let expected: &[(&str, usize)] = &[
        ("origin", offset_of!(Uniform, origin)),
        ("size", offset_of!(Uniform, size)),
        ("out_size", offset_of!(Uniform, out_size)),
        ("shadow_offset", offset_of!(Uniform, shadow_offset)),
        ("mask_size", offset_of!(Uniform, mask_size)),
        ("radius", offset_of!(Uniform, radius)),
        ("pad", offset_of!(Uniform, pad)),
        ("sigma", offset_of!(Uniform, sigma)),
        ("opacity", offset_of!(Uniform, opacity)),
        ("window_opacity", offset_of!(Uniform, window_opacity)),
        ("unused", offset_of!(Uniform, _unused)),
    ];
    assert_eq!(layout.fields.len(), expected.len(), "W member count");
    for (member, &(field, offset)) in layout.fields.iter().zip(expected) {
        assert_eq!(member.name.as_str(), field, "W.{field} name");
        assert_eq!(member.offset as usize, offset, "W.{field} offset");
    }
}

/// Guards against #8972 / #8770 regressing untyped `vec2` literals in `composite::SHADER`
/// from `int2` back to `float2` when lowering WGSL to MSL.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn composite_shader_lowers_to_msl_with_integer_vectors() {
    use rune_wgsl::{MslOptions, msl::emit_msl, parse_and_validate};
    use super::composite::SHADER;

    let module = parse_and_validate(SHADER).unwrap_or_else(|e| panic!("virtual_desktop: {e}"));
    let msl = emit_msl(&module, &MslOptions::default())
        .unwrap_or_else(|e| panic!("virtual_desktop: emit_msl failed: {e}"));
    for expected in [
        "(q >= int2(0))",
        "blur(p.xy, int2(1, 0),",
        "blur(p.xy, int2(0, 1),",
    ] {
        assert!(msl.source.contains(expected), "missing `{expected}` in MSL:\n{}", msl.source);
    }
    assert!(!msl.source.contains("q >= float2(0)"), "MSL:\n{}", msl.source);
    assert!(!msl.source.contains("blur(p.xy, float2("), "MSL:\n{}", msl.source);

    #[cfg(target_os = "macos")]
    {
        use std::io::Write as _;
        use std::process::{Command, Stdio};

        let has_metal = Command::new("xcrun")
            .args(["-sdk", "macosx", "metal", "--version"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if has_metal {
            let out_air = std::env::temp_dir()
                .join(format!("rune_virtual_desktop_composite_{}.air", std::process::id()));
            let mut child = Command::new("xcrun")
                .args([
                    "-sdk",
                    "macosx",
                    "metal",
                    "-x",
                    "metal",
                    "-std=metal3.0",
                    "-Wno-unused-variable",
                    "-c",
                    "-",
                    "-o",
                ])
                .arg(&out_air)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn xcrun metal");
            child.stdin.take().unwrap().write_all(msl.source.as_bytes()).unwrap();
            let out = child.wait_with_output().expect("wait xcrun metal");
            drop(std::fs::remove_file(&out_air));
            assert!(
                out.status.success(),
                "virtual_desktop: xcrun metal failed:\n{}{}\n--- MSL ---\n{}",
                String::from_utf8_lossy(&out.stderr),
                String::from_utf8_lossy(&out.stdout),
                msl.source,
            );
        }
    }
}

#[test]
fn virtual_desktop_window_follows_fit_content_height_and_resize_window() {
    use crate::{App, AppSpec, El, WindowSpec, col, el};
    fn view(rows: &usize, _: &mut crate::Cx<usize>) -> El {
        col().key("root").w_full()
            .child(el().key("head").size(50.0, 50.0))
            .children((0..*rows).map(|i| el().key(format!("row{i}")).size(100.0, 40.0)))
    }
    let app = App::new(AppSpec::new("fit", (300.0, 400.0), || 1usize, view)).fit_content_height();
    let mut w = Window::new(WindowSpec::from_app("fit", app), None, &Args::default(), true, true, 1.0);
    let desktop = VirtualDesktop::from_script(None, 1.0).unwrap();
    w.start(&desktop);
    assert_eq!(w.frame()[2..4], [300.0, 90.0], "opens at content height");

    w.advance(0.0);
    w.rt_mut::<usize>().update(|rows, _| *rows = 2);
    // Run 2 seconds of virtual time so the fit-height spring settles.
    for _ in 0..120 {
        w.advance(1.0 / 60.0);
    }
    assert_eq!(w.frame()[2..4], [300.0, 130.0], "grows to match new content height");

    // Explicit Tx::resize_window_instant updates the window frame too.
    w.rt_mut::<usize>().update(|_, tx| tx.resize_window_instant((360.0, 130.0)));
    w.advance(1.0 / 60.0);
    w.advance(1.0 / 60.0);
    assert_eq!(w.frame()[2..4], [360.0, 130.0], "Tx::resize_window_instant resizes virtual desktop window");
}

#[test]
fn bottom_anchored_fit_content_height_keeps_bottom_edge_fixed_across_spring_and_retarget() {
    use crate::{App, AppSpec, El, ResizeAnchor, WindowOptions, WindowSpec, col, el};
    fn view(rows: &usize, _: &mut crate::Cx<usize>) -> El {
        col().key("root").w_full()
            .children((0..*rows).map(|i| el().key(format!("row{i}")).size(100.0, 40.0)))
            .child(el().key("query").size(100.0, 50.0))
    }
    let app = App::new(AppSpec::new("launcher", (400.0, 300.0), || 1usize, view))
        .window_options({ let mut __o: crate::WindowOptions = Default::default(); __o.position = Some((200, 700)); __o })
        .fit_content_height()
        .resize_anchor(ResizeAnchor::Bottom);
    let mut w = Window::new(WindowSpec::from_app("launcher", app), None, &Args::default(), true, true, 1.0);
    let desktop = VirtualDesktop::from_script(None, 1.0).unwrap();
    w.start(&desktop);
    assert_eq!(w.frame(), [200.0, 700.0, 400.0, 90.0]);
    let pinned_bottom = w.frame()[1] + w.frame()[3];
    assert_eq!(pinned_bottom, 790.0);

    w.advance(0.0);
    // Grow from 1 row (90 pt) to 5 rows (250 pt) on a spring: every intermediate frame must keep bottom == 790.
    w.rt_mut::<usize>().update(|rows, tx| { *rows = 5; tx.animated(); });
    let mut saw_mid = false;
    for step in 0..15 {
        w.advance(1.0 / 60.0);
        let f = w.frame();
        if f[3] > 90.0 && f[3] < 250.0 { saw_mid = true; }
        assert!(((f[1] + f[3]) - pinned_bottom).abs() < 1e-3, "step {step} drifted bottom: {f:?}");
    }
    assert!(saw_mid, "expected animated intermediate height before retarget");

    // Retarget mid-flight to 2 rows (130 pt): bottom still stays pinned at 790 through settle.
    w.rt_mut::<usize>().update(|rows, tx| { *rows = 2; tx.animated(); });
    for step in 0..120 {
        w.advance(1.0 / 60.0);
        let f = w.frame();
        assert!(((f[1] + f[3]) - pinned_bottom).abs() < 1e-3, "retarget step {step} drifted bottom: {f:?}");
    }
    assert_eq!(w.frame(), [200.0, 660.0, 400.0, 130.0]);

    // Switching anchor dynamically with Tx::set_resize_anchor in the same turn as resize_window_instant applies immediately.
    w.rt_mut::<usize>().update(|_, tx| {
        tx.set_resize_anchor(ResizeAnchor::TopRight);
        tx.resize_window_instant((300.0, 130.0));
    });
    w.advance(1.0 / 60.0);
    w.advance(1.0 / 60.0);
    assert_eq!(w.frame(), [300.0, 660.0, 300.0, 130.0], "TopRight kept right edge at 600 and top at 660");
}

#[test]
fn virtual_desktop_window_applies_size_limits_before_resize_and_persists_across_reopen() {
    use crate::{App, AppSpec, WindowOptions, WindowSpec, el};
    let handle = crate::WindowHandle::new("device");
    let mut spec = AppSpec::new("device", (420.0, 560.0), || (), |_, _| el().size(100.0, 100.0));
    spec.min_size = Some((420.0, 560.0));
    let app = App::new(spec)
        .keep_running()
        .window_options({ let mut __o: crate::WindowOptions = Default::default(); __o.position = Some((100, 100)); __o });
    let mut w = Window::new(WindowSpec::from_app("device", app), Some(handle.clone()), &Args::default(), true, true, 1.0);
    let desktop = VirtualDesktop::from_script(None, 1.0).unwrap();
    w.start(&desktop);
    w.advance(0.0);
    assert_eq!(w.frame()[2..4], [420.0, 560.0]);

    // Before lowering limits, resize_window_instant clamps to AppSpec::min_size (420x560).
    w.rt_mut::<()>().update(|_, tx| tx.resize_window_instant((200.0, 240.0)));
    w.advance(1.0 / 60.0);
    w.advance(1.0 / 60.0);
    assert_eq!(w.frame()[2..4], [420.0, 560.0], "open-time floor must clamp resize before limits change");

    // Lowering limits and resizing in the SAME turn reaches 200x240 immediately.
    w.rt_mut::<()>().update(|_, tx| {
        tx.set_window_size_limits(Some((200.0, 240.0)), None);
        tx.resize_window_instant((200.0, 240.0));
    });
    w.advance(1.0 / 60.0);
    w.advance(1.0 / 60.0);
    assert_eq!(w.frame()[2..4], [200.0, 240.0], "same-turn set_window_size_limits must apply before resize clamp");

    // Raising min and setting max clamps both directions.
    w.rt_mut::<()>().update(|_, tx| {
        tx.set_window_size_limits(Some((300.0, 320.0)), Some((500.0, 600.0)));
        tx.resize_window_instant((800.0, 900.0));
    });
    w.advance(1.0 / 60.0);
    w.advance(1.0 / 60.0);
    assert_eq!(w.frame()[2..4], [500.0, 600.0], "max limit must cap resize");

    // Clearing both limits (None, None) removes the floor instead of reverting to 420x560.
    w.rt_mut::<()>().update(|_, tx| {
        tx.set_window_size_limits(None, None);
        tx.resize_window_instant((120.0, 140.0));
    });
    w.advance(1.0 / 60.0);
    w.advance(1.0 / 60.0);
    assert_eq!(w.frame()[2..4], [120.0, 140.0], "clearing limits removes both floor and ceiling");

    // WindowHandle::set_size_limits queues before WindowHandle::resize_instant and persists across close/reopen.
    handle.set_size_limits(Some((260.0, 280.0)), Some((400.0, 420.0)));
    handle.resize_instant((100.0, 100.0));
    let _ = w.drain(&desktop, 0.1);
    w.advance(1.0 / 60.0);
    w.advance(1.0 / 60.0);
    assert_eq!(w.frame()[2..4], [260.0, 280.0], "WindowHandle::set_size_limits must apply before resize");

    handle.close();
    let _ = w.drain(&desktop, 0.2);
    assert!(!w.visible());
    handle.open();
    handle.resize_instant((100.0, 100.0));
    let _ = w.drain(&desktop, 0.3);
    w.advance(1.0 / 60.0);
    w.advance(1.0 / 60.0);
    assert!(w.visible());
    assert_eq!(w.frame()[2..4], [260.0, 280.0], "runtime size limits must persist across close and reopen");
}

#[test]
fn virtual_desktop_centered_opens_at_center_window_position_without_moving_default() {
    use crate::{App, AppSpec, WindowSpec, col, el};
    let desktop = VirtualDesktop::from_script(None, 1.0).unwrap();
    let display = desktop.primary().frame.map(|v| v as f32);

    // Default unpositioned window keeps VirtualDesktop::open_at geometric centering.
    let plain = App::new(AppSpec::new("plain", (600.0, 400.0), || (), |_, _| el()));
    let mut w_plain = Window::new(WindowSpec::from_app("plain", plain), None, &Args::default(), true, true, 1.0);
    w_plain.start(&desktop);
    assert_eq!(w_plain.frame(), desktop.open_at(None, (600.0, 400.0)));

    // App::centered() opens at frame::target(..., center: true, ...), matching Tx::center_window()
    // so calling center_window() afterwards does not jump.
    let centered = App::new(AppSpec::new("centered", (600.0, 400.0), || (), |_, _| el())).centered();
    let mut w_centered = Window::new(WindowSpec::from_app("centered", centered), None, &Args::default(), true, true, 1.0);
    w_centered.start(&desktop);
    let expected = crate::window::frame::target(
        [display[0], display[1], 600.0, 400.0],
        None,
        (0.0, 0.0),
        true,
        display,
        crate::ResizeAnchor::TopLeft,
        None,
    );
    assert_eq!(w_centered.frame(), expected);
    w_centered.advance(0.0);
    w_centered.rt_mut::<()>().update(|_, tx| tx.center_window());
    w_centered.advance(1.0 / 60.0);
    w_centered.advance(1.0 / 60.0);
    assert_eq!(w_centered.frame(), expected, "center_window() after App::centered() must stay put");

    // fit_content_height().centered() centres using the fitted height.
    let fitted = App::new(AppSpec::new("fitted", (400.0, 500.0), || (), |_, _| {
        col().w_full().child(el().size(100.0, 120.0))
    }))
    .fit_content_height()
    .centered();
    let mut w_fitted = Window::new(WindowSpec::from_app("fitted", fitted), None, &Args::default(), true, true, 1.0);
    w_fitted.start(&desktop);
    let expected_fitted = crate::window::frame::target(
        [display[0], display[1], 400.0, 120.0],
        None,
        (0.0, 0.0),
        true,
        display,
        crate::ResizeAnchor::TopLeft,
        None,
    );
    assert_eq!(w_fitted.frame(), expected_fitted);
}

#[test]
fn virtual_desktop_resize_window_preserves_same_turn_aspect_ratio_inside_display() {
    use crate::{App, AppSpec, WindowSpec, el};
    let desktop = VirtualDesktop::from_script(None, 1.0).unwrap();
    let display = desktop.primary().frame.map(|v| v as f32);
    let app = App::new(AppSpec { min_size: Some((200.0, 200.0)), ..AppSpec::new("device", (360.0, 780.0), || (), |_, _| el()) });
    let mut win = Window::new(WindowSpec::from_app("device", app), None, &Args::default(), true, true, 1.0);
    win.start(&desktop);
    win.advance(0.0);
    win.rt_mut::<()>().update(|_, tx| {
        tx.set_window_aspect_ratio(Some((9.0, 19.5)));
        tx.resize_window_instant((900.0, 1950.0));
    });
    win.advance(1.0 / 60.0);
    win.advance(1.0 / 60.0);
    let frame = win.frame();
    assert_eq!(frame[3], display[3]);
    let expected_w = (f64::from(display[3]) * 9.0 / 19.5).round() as f32;
    assert!((frame[2] - expected_w).abs() <= 1.0, "expected width ~{expected_w}, got {frame:?}");
    assert!(((frame[2] / frame[3]) - (9.0 / 19.5)).abs() < 2e-3);
}

#[test]
fn virtual_desktop_reports_frames_to_on_frame_encoded() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();
    let dir = std::env::temp_dir().join(format!("rune-desktop-encoded-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let backdrop = dir.join("backdrop.png");
    crate::tooling::test_png::RgbaImage::from_pixel(64, 64, [64, 64, 64, 255]).save(&backdrop).unwrap();
    let snap = dir.join("out.png");
    let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let log = seen.clone();
    let app = crate::App::new(crate::AppSpec::new("enc", (20.0, 20.0), || (), |_, _| crate::el()))
        .on_frame_encoded(move |f| {
            log.borrow_mut().push((f.seq(), f.outcome(), f.window().map(str::to_owned), f.refresh_hz()));
        });
    let args = [
        "--desktop", backdrop.to_str().unwrap(),
        "--at", "0.1", "--fps", "30", "--scale", "1",
        "--snap", snap.to_str().unwrap(),
    ];
    crate::tooling::headless(app, Args::parse_from(args.map(String::from).into()));
    std::fs::remove_dir_all(&dir).unwrap();
    let seen = seen.borrow();
    assert_eq!(seen.len(), 4, "frames 0..=3 at 30 fps must report to on_frame_encoded: {seen:?}");
    for (i, (seq, outcome, window, hz)) in seen.iter().enumerate() {
        assert_eq!((*seq, *outcome, window.as_deref(), *hz), (i as u64, crate::FrameOutcome::Drawn, Some("main"), Some(30.0)));
    }
}

#[test]
fn virtual_desktop_validates_crops_and_runs_dynamic_window_on_ready() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();
    let dir = std::env::temp_dir().join(format!("rune-desktop-parity-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let backdrop = dir.join("backdrop.png");
    crate::tooling::test_png::RgbaImage::from_pixel(64, 64, [40, 40, 40, 255]).save(&backdrop).unwrap();

    // 1. Out-of-bounds `--crop` in `--desktop` returns a clear validation error instead of empty tiles.
    let strip_out = dir.join("strip.png");
    let bad_crop_args = [
        "--desktop", backdrop.to_str().unwrap(),
        "--scale", "1", "--frames", "1",
        "--crop", "48,48,32,32",
        "--strip", strip_out.to_str().unwrap(),
    ];
    let bad_app = crate::App::new(crate::AppSpec::new("crop", (20.0, 20.0), || (), |_, _| crate::el()));
    let Err(err) = crate::tooling::try_headless(bad_app, Args::parse_from(bad_crop_args.map(String::from).into())) else {
        panic!("out-of-bounds --crop must fail validation in --desktop");
    };
    let err_msg = err.message();
    assert!(
        err_msg.contains("--crop") && err_msg.contains("outside the 64x64 frame"),
        "unexpected error: {err_msg}"
    );

    // 2. Dynamically opened window (`open_window` from `main`'s `on_ready` at k = 1) runs its own
    //    `on_ready` on k = 2 in `--desktop --realtime`.
    let ready_log = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    let log_main = ready_log.clone();
    let log_child = ready_log.clone();
    let main_app = crate::App::new(crate::AppSpec::new("main", (24.0, 24.0), || (), |_, _| crate::el()))
        .on_ready(move |h| {
            log_main.borrow_mut().push(h.key().to_owned());
            let log_c = log_child.clone();
            let child = crate::App::new(crate::AppSpec::new("child", (20.0, 20.0), || (), |_, _| crate::el()))
                .on_ready(move |ch| {
                    log_c.borrow_mut().push(ch.key().to_owned());
                });
            crate::open_window(crate::WindowSpec::from_app("child", child));
        });
    let snap = dir.join("ready.png");
    let ready_args = [
        "--desktop", backdrop.to_str().unwrap(),
        "--realtime", "--fps", "60", "--at", "0.05", "--scale", "1",
        "--snap", snap.to_str().unwrap(),
    ];
    crate::tooling::try_headless(main_app, Args::parse_from(ready_args.map(String::from).into()))
        .map_err(|e| e.message())
        .expect("--desktop --realtime run");
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(&*ready_log.borrow(), &["main".to_owned(), "child".to_owned()]);
}

#[cfg(feature = "keys-overlay")]
#[test]
fn feed_keycap_overlay_routes_keys_chords_physical_presses_and_clicks() {
    use crate::input::keycaps::{Corner, Overlay};
    use crate::tooling::{Ev, Pos};
    use crate::{Key, KeyEvent, KeyPlatform, Mods, PhysicalInput, PhysicalKeyCode, Shortcut};

    let mut ov = Overlay::new((400.0, 300.0), 1.0, Some(Corner::default()), Some(true), true);
    let ev = |t: f64, kind: Kind| Ev { t, kind, pos: Pos::Xy(120.0, 80.0) };

    crate::tooling::feed_keycap_overlay(
        &mut ov,
        &ev(0.0, Kind::Key(KeyEvent { key: Key::Enter, mods: Mods::default() }, false)),
        0.0,
        0.0,
    );
    crate::tooling::feed_keycap_overlay(
        &mut ov,
        &ev(0.1, Kind::Shortcut(Shortcut::parse_on("Cmd+S", KeyPlatform::Mac).unwrap())),
        0.0,
        0.0,
    );
    crate::tooling::feed_keycap_overlay(
        &mut ov,
        &ev(
            0.2,
            Kind::Physical(PhysicalInput::Key {
                key: PhysicalKeyCode::KeyK,
                mods: Mods { cmd: true, ..Mods::default() },
                pressed: true,
                repeat: false,
                text: None,
                consumed_mods: Mods::default(),
            }),
        ),
        0.0,
        0.0,
    );
    crate::tooling::feed_keycap_overlay(&mut ov, &ev(0.25, Kind::Down), 120.0, 80.0);
    assert!(
        !ov.frame(0.26, 0.016, true).instances.is_empty(),
        "keycap and pointer overlay must emit instances after scripted events"
    );
}

#[test]
fn virtual_desktop_member_reports_srgb_blend_across_runtime_toggles() {
    use crate::{App, AppSpec, WindowSpec, el};

    let default_app = App::new(AppSpec::new("srgb", (64.0, 64.0), || (), |_, _| el()));
    let mut w = Window::new(WindowSpec::from_app("srgb", default_app), None, &Args::default(), true, true, 1.0);
    assert!(w.srgb_blend(), "desktop windows default to sRGB blending");

    w.rt_mut::<()>().update(|_, tx| tx.set_srgb_blend(false));
    w.advance(0.0);
    assert!(!w.srgb_blend(), "Tx::set_srgb_blend(false) updates Member::srgb_blend");

    w.rt_mut::<()>().update(|_, tx| tx.set_srgb_blend(true));
    w.advance(0.0);
    assert!(w.srgb_blend(), "Tx::set_srgb_blend(true) restores Member::srgb_blend");

    let linear_app = App::new(AppSpec::new("lin", (64.0, 64.0), || (), |_, _| el())).srgb_blend(false);
    let w_lin = Window::new(WindowSpec::from_app("lin", linear_app), None, &Args::default(), true, true, 1.0);
    assert!(!w_lin.srgb_blend(), "App::srgb_blend(false) propagates to Member::srgb_blend");
}

#[test]
fn desktop_translucent_srgb_windows_composite_in_srgb_leaving_linear_unchanged() {
    fn srgb_color(rgb: [u8; 3], a: f32) -> crate::Color {
        crate::Color {
            r: crate::color::srgb_decode(f32::from(rgb[0]) / 255.0),
            g: crate::color::srgb_decode(f32::from(rgb[1]) / 255.0),
            b: crate::color::srgb_decode(f32::from(rgb[2]) / 255.0),
            a,
        }
    }
    fn make_win(
        key: &'static str,
        init: fn() -> crate::Color,
        srgb: bool,
        pos: (i32, i32),
        size: (u32, u32),
    ) -> crate::WindowSpec<crate::Color> {
        let spec = crate::AppSpec::new(
            key,
            (1.0, 1.0),
            init,
            |c, _| crate::el().w_full().h_full().fill(*c),
        );
        crate::WindowSpec::new(key, spec)
            .srgb_blend(srgb)
            .options(
                crate::WindowOptions::default()
                    .transparent(true)
                    .borderless(true)
                    .position(pos)
                    .physical_size(size)
                    .macos(|m| m.shadow(false)),
            )
    }
    const WHITE_HALF: crate::Color = crate::Color { r: 1.0, g: 1.0, b: 1.0, a: 0.5 };
    const SRC: [u8; 3] = [220, 140, 80];

    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();
    let dir = std::env::temp_dir().join(format!("rune-desktop-srgb-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let render_case = |name: &str, size: (u32, u32), bg: [u8; 3], wins: Vec<crate::WindowSpec<crate::Color>>| {
        let backdrop = dir.join(format!("{name}-bg.png"));
        let snap = dir.join(format!("{name}-out.png"));
        crate::tooling::test_png::RgbaImage::from_pixel(size.0, size.1, [bg[0], bg[1], bg[2], 255])
            .save(&backdrop)
            .unwrap();
        let args = [
            "--desktop", backdrop.to_str().unwrap(),
            "--scale", "1", "--frames", "1",
            "--snap", snap.to_str().unwrap(),
        ];
        crate::try_run_windows_with_args_report(
            crate::RunOptions::default(),
            args.map(String::from),
            move |_| wins,
        )
        .unwrap()
        .expect("desktop run returns headless report");
        crate::tooling::test_png::open(&snap).unwrap()
    };
    let assert_close = |actual: [u8; 4], expected: [u8; 4], tol: i32, label: &str| {
        for ch in 0..4 {
            assert!(
                (i32::from(actual[ch]) - i32::from(expected[ch])).abs() <= tol,
                "{label}: channel {ch} got {actual:?}, expected {expected:?} (±{tol})",
            );
        }
    };
    let premult_srgb_over = |src: [u8; 3], a: f32, dst: [u8; 3]| -> [u8; 4] {
        let a_u8 = (a * 255.0).round() / 255.0;
        let ch = |i: usize| {
            let s = (f32::from(src[i]) * a).round() / 255.0;
            let d = f32::from(dst[i]) / 255.0;
            ((s + d * (1.0 - a_u8)) * 255.0).round().clamp(0.0, 255.0) as u8
        };
        [ch(0), ch(1), ch(2), 255]
    };
    let linear_over = |src: [u8; 3], a: f32, dst: [u8; 3]| -> [u8; 4] {
        let ch = |i: usize| {
            let s = crate::color::srgb_decode(f32::from(src[i]) / 255.0) * a;
            let d = crate::color::srgb_decode(f32::from(dst[i]) / 255.0);
            (crate::color::srgb_encode(s + d * (1.0 - a)) * 255.0).round().clamp(0.0, 255.0) as u8
        };
        [ch(0), ch(1), ch(2), 255]
    };

    // 1. Same-colour paper (243) at 46% alpha over a 243 backdrop must not produce a dark veil.
    let paper = render_case(
        "paper",
        (64, 64),
        [243, 243, 243],
        vec![make_win("veil", || srgb_color([243, 243, 243], 0.46), true, (16, 16), (32, 32))],
    );
    assert_eq!(paper.get_pixel(4, 4).0, [243, 243, 243, 255], "backdrop outside window unchanged");
    for y in 16..48 {
        for x in 16..48 {
            assert_close(paper.get_pixel(x, y).0, [243, 243, 243, 255], 1, "paper 46% over 243");
        }
    }

    // 2. 50% white over black: sRGB-blended matches premultiplied sRGB (~128), linear stays ~188.
    let over_black = render_case(
        "black",
        (64, 32),
        [0, 0, 0],
        vec![
            make_win("srgb", || WHITE_HALF, true, (4, 4), (24, 24)),
            make_win("linear", || WHITE_HALF, false, (36, 4), (24, 24)),
        ],
    );
    assert_close(over_black.get_pixel(16, 16).0, premult_srgb_over([255, 255, 255], 0.5, [0, 0, 0]), 1, "50% white sRGB over black");
    assert_close(over_black.get_pixel(48, 16).0, linear_over([255, 255, 255], 0.5, [0, 0, 0]), 1, "50% white linear over black");

    // 3. Mixed sRGB, linear, and opaque windows over a coloured backdrop in one desktop frame.
    let bg = [60, 120, 200];
    let mixed = render_case(
        "mixed",
        (96, 32),
        bg,
        vec![
            make_win("srgb", || srgb_color(SRC, 0.4), true, (4, 4), (24, 24)),
            make_win("linear", || srgb_color(SRC, 0.4), false, (36, 4), (24, 24)),
            make_win("opaque", || srgb_color(SRC, 1.0), true, (68, 4), (24, 24)),
        ],
    );
    assert_close(mixed.get_pixel(16, 16).0, premult_srgb_over(SRC, 0.4, bg), 1, "translucent sRGB over colour");
    assert_close(mixed.get_pixel(48, 16).0, linear_over(SRC, 0.4, bg), 1, "translucent linear over colour");
    assert_close(mixed.get_pixel(80, 16).0, [SRC[0], SRC[1], SRC[2], 255], 1, "opaque sRGB window");

    // 4. Overlapping translucent sRGB window over same-coloured opaque window shows no dark dip.
    let overlap = render_case(
        "overlap",
        (64, 64),
        [20, 20, 20],
        vec![
            make_win("base", || srgb_color([243, 243, 243], 1.0), true, (8, 8), (48, 48)),
            make_win("top", || srgb_color([243, 243, 243], 0.46), true, (16, 16), (32, 32)),
        ],
    );
    assert_close(overlap.get_pixel(12, 12).0, [243, 243, 243, 255], 1, "base paper window");
    assert_close(overlap.get_pixel(32, 32).0, [243, 243, 243, 255], 1, "translucent paper over paper");

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn virtual_desktop_window_opacity_spring_binding_and_zero_hit_passthrough() {
    let args = Args::default();
    let desktop = VirtualDesktop::from_script(None, 1.0).unwrap();
    let make = |key: &'static str| {
        let handle = crate::WindowHandle::new(key);
        let spec = crate::WindowSpec::new(
            key,
            crate::AppSpec::new(key, (200.0, 200.0), || (), |_, _| crate::el()),
        );
        let spec = crate::WindowSpec {
            options: { let mut __o: crate::WindowOptions = Default::default(); __o.position = Some((0, 0)); __o },
            ..spec
        };
        let mut w = Window::new(spec, Some(handle.clone()), &args, false, false, 1.0);
        w.start(&desktop);
        (w, handle)
    };
    let (bottom, _bottom_h) = make("bottom");
    let (top, top_h) = make("top");
    let mut desk = Desk {
        members: vec![Box::new(bottom), Box::new(top)],
        opened_on_frame: vec![None, None],
        z: vec![0, 1],
        focus: Focus::of(Some(1), true),
        pointer: Pointer::Out,
        files: Files::None,
        origin: (0.0, 0.0),
        scale: 1.0,
        clipboard: rune_transfer::clipboard::memory(),
        script_prefs: Default::default(),
    };

    // Full opacity hits the top window.
    assert_eq!(desk.members[1].opacity(), 1.0);
    assert_eq!(desk.hit((50.0, 50.0)), Some(1));

    // Spring fade to 0.4 interpolates across frames and keeps receiving pointer hits.
    top_h.set_opacity(0.4, Some(crate::Spring::new(0.25, 0.0)));
    desk.members[1].drain(&desktop, 0.0);
    desk.members[1].advance(0.0);
    let mut saw_mid = false;
    for k in 1..=120 {
        desk.members[1].drain(&desktop, k as f64 / 60.0);
        desk.members[1].advance(1.0 / 60.0);
        let o = desk.members[1].opacity();
        if o > 0.45 && o < 0.95 { saw_mid = true; }
        assert_eq!(desk.hit((50.0, 50.0)), Some(1), "opacity {o} > 0 must take hits");
    }
    assert!(saw_mid, "expected spring fade interpolation");
    assert!((desk.members[1].opacity() - 0.4).abs() <= 0.005);
    assert!((top_h.opacity() - 0.4).abs() <= 0.005);

    // Exact 0.0 passes pointer hits through to the window underneath without dropping focus.
    top_h.set_opacity(0.0, None);
    desk.members[1].drain(&desktop, 2.5);
    desk.members[1].advance(1.0 / 60.0);
    assert_eq!(desk.members[1].opacity(), 0.0);
    assert_eq!(desk.hit((50.0, 50.0)), Some(0));
    assert_eq!(desk.focus.key(), Some(1));

    // Binding to Live<f32> restores partial opacity and pointer hit-testing.
    let live = crate::Live::new(0.25_f32);
    top_h.bind_opacity(&live);
    desk.members[1].drain(&desktop, 2.6);
    desk.members[1].advance(1.0 / 60.0);
    assert_eq!(desk.members[1].opacity(), 0.25);
    assert_eq!(desk.hit((50.0, 50.0)), Some(1));

    live.set(0.75);
    desk.members[1].advance(1.0 / 60.0);
    assert_eq!(desk.members[1].opacity(), 0.75);
}

