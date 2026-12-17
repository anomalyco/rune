use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
#[cfg(feature = "json")]
use crate::{LottieAnimation, LottieControl, lottie, lottie_static};
use crate::{
    AnimPlayback, Color, Cx, ElementShader, Env, GridRow, LiveShape, Runtime, ShaderSpec,
    ShaderStatus, Shape, TextStyle, Track, Transform2D, VectorFit, VectorGroup, VectorPlayer,
    VectorScene, VectorShape, canvas, canvas_live, canvas_vector, canvas_vector_fit, canvas_with,
    el, grid,
};

const INVERT_WGSL: &str = r#"
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let c = rune_sample_srgb(in.uv);
    return rune_from_srgb(vec4<f32>(1.0 - c.rgb, c.a));
}
"#;

#[cfg(feature = "json")]
const MINIMAL_LOTTIE_JSON: &str = r#"{
  "v": "5.12.2",
  "nm": "Hook Test",
  "fr": 60,
  "ip": 0,
  "op": 60,
  "w": 100,
  "h": 100,
  "layers": [
    {
      "ty": 4,
      "nm": "Square",
      "ip": 0,
      "op": 60,
      "st": 0,
      "ks": {
        "p": { "a": 0, "k": [50, 50] },
        "a": { "a": 0, "k": [0, 0] },
        "s": { "a": 0, "k": [100, 100] },
        "r": { "a": 0, "k": 0 },
        "o": { "a": 0, "k": 100 }
      },
      "shapes": [
        { "ty": "rc", "p": { "a": 0, "k": [0, 0] }, "s": { "a": 0, "k": [20, 20] }, "r": { "a": 0, "k": 0 } },
        { "ty": "fl", "c": { "a": 0, "k": [1, 1, 1, 1] }, "o": { "a": 0, "k": 100 } }
      ]
    }
  ]
}"#;

#[test]
fn unregistered_hook_slot_dispatches_as_noop_and_first_registration_wins() {
    let slot: HookSlot<fn(u32) -> u32> = HookSlot::new();
    assert!(slot.get().is_none(), "fresh slot starts unregistered");

    let calls = AtomicUsize::new(0);
    if let Some(f) = slot.get() {
        calls.fetch_add(f(1) as usize, Ordering::Relaxed);
    }
    assert_eq!(
        calls.load(Ordering::Relaxed),
        0,
        "unregistered hook dispatch must be a no-op with zero panics"
    );

    fn add_one(v: u32) -> u32 {
        v + 1
    }
    fn add_hundred(v: u32) -> u32 {
        v + 100
    }

    slot.register(add_one);
    assert_eq!(slot.get().map(|f| f(41)), Some(42));

    // Subsequent registrations are idempotent no-ops (OnceLock semantics).
    slot.register(add_hundred);
    assert_eq!(slot.get().map(|f| f(41)), Some(42));
}

#[test]
fn vector_shape_lottie_and_grid_constructors_register_and_render_identically() {
    let shape = Shape::new().rect([0.0, 0.0, 24.0, 24.0], Color::WHITE);
    let _ = el().size(24.0, 24.0).shape(shape.clone());
    assert!(
        vector().is_some(),
        "El::shape must register the vector subsystem hook"
    );

    // 1. Static canvas + shape_with emit geometry through the hook.
    let mut rt_static = Runtime::new(
        shape.clone(),
        |s: &Shape, _: &mut Cx<Shape>| {
            el().size(80.0, 40.0)
                .child(canvas(s.clone()).size(24.0, 24.0))
                .child(
                    canvas_with(|size, _| {
                        Shape::new().rect([0.0, 0.0, size[0], size[1]], Color::WHITE)
                    })
                    .size(20.0, 20.0),
                )
        },
        (80.0, 40.0),
        Env::new(true, 1.0),
    );
    rt_static.frame(0.0);
    assert!(
        rt_static.instances.len() >= 2,
        "canvas and canvas_with must emit shape instances via VectorHooks"
    );

    // 2. VectorScene + Lottie constructors emit geometry identically.
    let scene = Arc::new(
        VectorScene::new(100.0, 100.0).group(
            VectorGroup::new()
                .transform(
                    Track::at(0.0, Transform2D::new().translated([0.0, 0.0]))
                        .linear(1.0, Transform2D::new().translated([30.0, 0.0])),
                )
                .shape(VectorShape::rect([0.0, 0.0, 20.0, 20.0]).fill_color(Color::WHITE)),
        ),
    );
    let mut rt_vec = Runtime::new(
        Arc::clone(&scene),
        |s: &Arc<VectorScene>, _: &mut Cx<Arc<VectorScene>>| {
            el().size(200.0, 100.0)
                .child(canvas_vector(s, 0.5).size(100.0, 100.0))
                .child(canvas_vector_fit(Arc::clone(s), 0.0, VectorFit::Contain).size(100.0, 100.0))
        },
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt_vec.frame(0.0);
    assert!(
        rt_vec.instances.len() >= 2,
        "canvas_vector and canvas_vector_fit must emit instances via VectorHooks"
    );

    // 3. LiveShape updates splice cleanly through VectorHooks.
    let live = LiveShape::default();
    let mut player = VectorPlayer::new(scene).with_playback(AnimPlayback::play().once());
    assert!(player.step_and_sync(0.0, false, true, &live).changed);
    let mut rt_live = Runtime::new(
        live.clone(),
        |l: &LiveShape, _: &mut Cx<LiveShape>| canvas_live(l).size(100.0, 100.0),
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt_live.frame(0.0);
    let x0 = rt_live.instances[0].rect[0];
    assert!(player.step_and_sync(0.5, false, true, &live).changed);
    rt_live.frame(0.5);
    let x1 = rt_live.instances[0].rect[0];
    assert!(
        x1 > x0 + 10.0,
        "LiveShape active splice must advance x from {x0} to ~15, got {x1}"
    );

    // 4. Lottie constructors render via VectorHooks.
    #[cfg(feature = "json")]
    {
        let anim =
            Arc::new(LottieAnimation::from_json_str(MINIMAL_LOTTIE_JSON).expect("valid lottie"));
        let ctrl = LottieControl::new(Arc::clone(&anim));
        let mut rt_lottie = Runtime::new(
            (ctrl, anim),
            |(c, a): &(LottieControl, Arc<LottieAnimation>), _: &mut Cx<_>| {
                el().size(200.0, 100.0)
                    .child(lottie(c).size(100.0, 100.0))
                    .child(
                        lottie_static(Arc::clone(a), 0.25, VectorFit::Contain).size(100.0, 100.0),
                    )
            },
            (200.0, 100.0),
            Env::new(true, 1.0),
        );
        rt_lottie.frame(0.0);
        assert!(
            rt_lottie.instances.len() >= 2,
            "lottie and lottie_static must emit instances via VectorHooks"
        );
    }

    // 5. GridRow::shape renders overlay vector strokes through VectorHooks.
    let row = Rc::new(
        GridRow::new("abc", Vec::new(), TextStyle::new(13.0, 400.0))
            .shape(Shape::new().rect([0.0, 0.0, 16.0, 4.0], Color::WHITE)),
    );
    let mut rt_grid = Runtime::new(
        row,
        |r: &Rc<GridRow>, _: &mut Cx<Rc<GridRow>>| grid(10, 8.0, 16.0, vec![Rc::clone(r)]).size(80.0, 32.0),
        (80.0, 32.0),
        Env::new(true, 1.0),
    );
    rt_grid.frame(0.0);
    assert!(
        !rt_grid.instances.is_empty(),
        "GridRow::shape must paint overlay geometry via VectorHooks"
    );
}

#[test]
fn shader_constructors_register_shader_hook_and_emit_draw_identically() {
    let spec = ShaderSpec::new(INVERT_WGSL);
    let elem_shader = ElementShader::new(&spec).uniform_f32(0.75);
    assert!(
        shader().is_some(),
        "ElementShader::new must register the shader subsystem hook"
    );

    let mut rt = Runtime::new(
        (spec.clone(), elem_shader),
        |(s, sh): &(ShaderSpec, ElementShader), cx: &mut Cx<_>| {
            let key = match cx.shader_status(s) {
                ShaderStatus::Pending => "pending",
                ShaderStatus::Ready => "ready",
                ShaderStatus::Failed => "failed",
            };
            el().key(key)
                .size(32.0, 32.0)
                .fill(Color::WHITE)
                .shader(sh.clone())
        },
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.find("pending").is_some());
    assert_eq!(
        rt.core().element_shaders().len(),
        1,
        "El::shader must emit an ElementShaderDraw via ShaderHooks"
    );
    assert_eq!(rt.core().element_shaders()[0].spec, spec);

    rt.set_shader_status(&spec, ShaderStatus::Ready);
    rt.frame(1.0 / 60.0);
    assert!(
        rt.find("ready").is_some(),
        "Cx::shader_status rebuilds cleanly after Runtime::set_shader_status"
    );
}

#[cfg(feature = "media")]
#[test]
fn video_and_native_surface_register_video_hook_and_emit_surface_draw() {
    use crate::{NativeSurface, SurfaceFit, Video};

    let surf = NativeSurface::new();
    let _ = el()
        .size(40.0, 20.0)
        .native_surface(&surf, SurfaceFit::Fit);
    assert!(
        video().is_some(),
        "El::native_surface must register the video subsystem hook"
    );

    let mut rt_surf = Runtime::new(
        surf,
        |s: &NativeSurface, _: &mut Cx<NativeSurface>| {
            el().key("surf")
                .size(40.0, 20.0)
                .native_surface(s, SurfaceFit::Fit)
        },
        (40.0, 20.0),
        Env::new(true, 1.0),
    );
    rt_surf.frame(0.0);
    assert_eq!(
        rt_surf.surfaces.len(),
        1,
        "El::native_surface must emit SurfaceDraw via VideoHooks"
    );
    assert!(!rt_surf.core().has_pull_video_surface());

    let clip = Video::file("/nonexistent/hook-test.mp4");
    let mut rt_vid = Runtime::new(
        clip,
        |v: &Video, _: &mut Cx<Video>| {
            el().key("clip")
                .size(32.0, 18.0)
                .video(v, SurfaceFit::Fit)
        },
        (32.0, 18.0),
        Env::new(true, 1.0),
    );
    rt_vid.frame(0.0);
    assert_eq!(
        rt_vid.surfaces.len(),
        1,
        "El::video must emit SurfaceDraw via VideoHooks"
    );
    assert!(rt_vid.core().has_pull_video_surface());
    assert_eq!(rt_vid.core().videos().len(), 1);

    // Direct Runtime::surfaces / surfaces_mut access also registers VideoHooks.
    let mut rt_direct = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| el().size(16.0, 16.0),
        (16.0, 16.0),
        Env::new(true, 1.0),
    );
    assert!(rt_direct.surfaces().is_empty());
    assert!(rt_direct.surfaces_mut().is_empty());
    assert!(video().is_some());
}

#[test]
fn icon_constructors_register_icon_hook_and_render_leaf_inline_pill_and_snapshot_identically() {
    use crate::{HelpKey, HelpLook, Icon, InlineIcon, PaintCommand, PillStyle, icon as icon_el, text};

    static SQUARE_ICON: Icon = Icon {
        name: "hook-square",
        view: 16.0,
        body: r#"<rect x="2" y="2" width="12" height="12" fill="currentColor"/>"#,
    };

    let _ = icon_el(&SQUARE_ICON, 16.0);
    assert!(
        super::icon().is_some(),
        "icon() must register the SVG icon subsystem hook"
    );

    let _ = InlineIcon::glyph(&SQUARE_ICON);
    let _ = HelpKey::icon(&SQUARE_ICON, "K");
    let _ = HelpKey::cmd();
    let _ = HelpKey::modifier_icon("⌘");
    let _ = HelpLook::system(true).keycap_icon(HelpKey::modifier_icon);

    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            let body = TextStyle::new(14.0, 400.0);
            el().size(240.0, 80.0)
                .child(icon_el(&SQUARE_ICON, 16.0).key("leaf").color(Color::WHITE))
                .child(
                    text("hello world")
                        .key("inline")
                        .font(body)
                        .inline_icon(0, InlineIcon::glyph(&SQUARE_ICON).size(14.0))
                        .pill(6..11, PillStyle::new().icon(&SQUARE_ICON).fg(Color::WHITE)),
                )
        },
        (240.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(
        !rt.instances.is_empty(),
        "leaf, inline, and pill icons must emit GPU instances via IconHooks"
    );

    let snap = rt.frame_snapshot(0.0);
    let icon_cmds = snap
        .snapshot
        .commands
        .iter()
        .filter(|cmd| matches!(cmd, PaintCommand::Icon { .. }))
        .count();
    assert!(
        icon_cmds >= 3,
        "frame_snapshot must emit PaintCommand::Icon for leaf, inline, and pill icons, got {icon_cmds}"
    );
}

#[test]
fn native_view_constructors_register_hook_and_record_draws_identically() {
    use crate::NativeView;

    let slot = NativeView::new();
    assert!(
        native_view_paint_hook_registered(),
        "NativeView::new must register the native-view paint hook"
    );
    #[cfg(target_os = "macos")]
    assert!(
        crate::native_view::macos::native_views_hook_registered(),
        "NativeView::new must register the macOS NativeViews host hook"
    );
    #[cfg(target_os = "windows")]
    assert!(
        crate::native_view::windows::native_views_hook_registered(),
        "NativeView::new must register the Windows NativeViews host hook"
    );
    #[cfg(all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    ))]
    assert!(
        crate::native_view::linux::native_views_hook_registered(),
        "NativeView::new must register the Linux NativeViews host hook"
    );

    let mut rt = Runtime::new(
        slot,
        |s: &NativeView, _: &mut Cx<NativeView>| {
            el().size(200.0, 120.0)
                .child(el().key("nv").size(120.0, 80.0).radius(8.0).native_view(s))
        },
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(
        rt.native_views().len(),
        1,
        "El::native_view must record a NativeViewDraw via NativeViewPaintHooks"
    );
    assert_eq!(rt.native_views()[0].rect, [0.0, 0.0, 120.0, 80.0]);
}

#[test]
fn popup_menu_file_dialog_drag_out_and_clipboard_constructors_register_hooks() {
    use std::path::PathBuf;

    use crate::{
        DragItem, FileDialogOptions, PopupItem, PopupMenu, TextEdit, text, text_input,
    };

    // 1. PopupMenu constructor + Tx::popup_menu register and dispatch cleanly.
    let menu = PopupMenu::new().item(PopupItem::new("a", "Alpha"));
    #[cfg(not(target_arch = "wasm32"))]
    assert!(
        crate::popup_menu::popup_menu_hook_registered(),
        "PopupMenu::new must register the popup-menu host hook"
    );
    let mut rt_popup = Runtime::new(
        Option::<String>::None,
        |_: &Option<String>, _: &mut Cx<Option<String>>| el().key("btn").size(80.0, 32.0),
        (100.0, 60.0),
        Env::new(true, 1.0),
    );
    rt_popup.frame(0.0);
    rt_popup.update(|_, tx| {
        tx.popup_menu(menu.clone(), "btn", |s: &mut Option<String>, picked, _| {
            *s = picked.map(str::to_owned);
        });
    });
    assert_eq!(rt_popup.popup_menu(), Some(&menu));
    rt_popup.resolve_popup(Some("a")).expect("resolve popup");
    rt_popup.frame(1.0 / 60.0);
    assert_eq!(rt_popup.state.as_deref(), Some("a"));

    // 2. FileDialogOptions + Tx::open_file register and resolve cleanly.
    let opts = FileDialogOptions {
        title: "Open".into(),
        ..Default::default()
    };
    #[cfg(not(target_arch = "wasm32"))]
    assert!(
        crate::file_dialog::file_dialog_hook_registered(),
        "FileDialogOptions::default must register the file-dialog host hook"
    );
    let mut rt_fd = Runtime::new(
        Option::<PathBuf>::None,
        |_: &Option<PathBuf>, _: &mut Cx<Option<PathBuf>>| el().size(80.0, 32.0),
        (100.0, 60.0),
        Env::new(true, 1.0),
    );
    rt_fd.frame(0.0);
    rt_fd.update(|_, tx| {
        tx.open_file(opts.clone(), |s: &mut Option<PathBuf>, res, _| {
            if let Ok(path) = res {
                *s = path;
            }
        });
    });
    assert!(rt_fd.file_dialog().is_some());
    rt_fd
        .resolve_file_dialog(Some(PathBuf::from("example.txt")))
        .expect("resolve file dialog");
    rt_fd.frame(1.0 / 60.0);
    assert_eq!(rt_fd.state.as_deref(), Some(std::path::Path::new("example.txt")));

    // 3. El::drag_out, text_input, El::selectable, El::on_paste, and Tx::copy register hooks.
    let _ = el().drag_out(|_: &()| Some(DragItem::new().text("drag-item")));
    #[cfg(not(target_arch = "wasm32"))]
    assert!(
        crate::drag_out::drag_out_hook_registered(),
        "El::drag_out must register the drag-out host hook"
    );

    let edit = TextEdit::default();
    let _ = text_input(&edit, TextStyle::new(14.0, 400.0));
    let _ = text("selectable").selectable(true);
    let _ = el().on_paste(|_: &mut (), _: &str, _: &mut crate::Tx| {});

    let board = crate::clipboard::memory();
    let mut rt_clip = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| el().size(64.0, 32.0),
        (64.0, 32.0),
        Env::new(true, 1.0),
    );
    rt_clip.use_clipboard(&board);
    rt_clip.update(|_, tx| tx.copy("hook-clipboard"));
    rt_clip.frame(0.0);
    #[cfg(not(target_arch = "wasm32"))]
    assert!(
        crate::clipboard::clipboard_hook_registered(),
        "Tx::copy / text_input / El::selectable must register the clipboard hook"
    );
    assert_eq!(
        board.text().as_deref().map(String::as_str),
        Some("hook-clipboard")

    );
}

#[test]
fn element_shader_and_compositor_builders_register_metal_wgsl_compiler() {
    struct NoopCompositor;
    impl crate::compose::Compositor<()> for NoopCompositor {
        fn render(&mut self, _f: &mut crate::compose::Frame<'_, ()>) {}
    }

    struct NoopEffectCompositor;
    impl crate::compose::EffectCompositor for NoopEffectCompositor {
        fn render(&mut self, _f: &mut crate::compose::PaintFrame<'_>) {}
    }

    let _shader = ElementShader::new(INVERT_WGSL);
    let _app = crate::App::new(crate::AppSpec::new("hook", (32.0, 32.0), || (), |_, _| el()))
        .compositor(NoopCompositor);
    let _eff = crate::App::new(crate::AppSpec::new("hook-eff", (32.0, 32.0), || (), |_, _| el()))
        .effect_compositor(NoopEffectCompositor);
    let _shared = crate::SharedWindowSpec::new("shared", "Shared", (32.0, 32.0), |_, _| el())
        .compositor(NoopCompositor);
    let _overlay = crate::OverlaySpec::new("overlay", (32.0, 32.0), |_, _| el())
        .compositor(NoopCompositor);

    #[cfg(all(target_vendor = "apple", feature = "metal-backend", feature = "metal-wgsl-compiler"))]
    assert!(
        crate::gpu::metal::wgsl_compiler_registered(),
        "ElementShader and Compositor builders must register the native Metal WGSL compiler hook"
    );
}

#[test]
fn edit_constructors_register_edit_and_selection_hooks_and_dispatch_identically() {
    use crate::{
        App, AppSpec, El, Ime, Key, KeyEvent, Mods, SecretInput, TextEdit, edit_access,
        edit_access_opt, secret_input, text_input,
    };

    struct EditState {
        body: TextEdit,
    }

    let body = TextEdit::new("hello");
    let _ = text_input(&body, TextStyle::new(14.0, 400.0));
    assert!(
        edit().is_some(),
        "text_input must register EDIT_HOOK"
    );
    assert!(
        selection().is_some(),
        "EDIT_HOOK registration must also register SELECTION_HOOK"
    );

    // Additional edit/IME entrypoints also register cleanly.
    let _ = El::text_input_owned(TextEdit::new("owned"), TextStyle::new(14.0, 400.0));
    let secret = SecretInput::new("secret");
    let _ = secret_input(&secret, TextStyle::new(14.0, 400.0));
    let _access = edit_access(|s: &mut EditState| &mut s.body);
    let _access_opt = edit_access_opt(|s: &mut EditState| Some(&mut s.body));
    let _ = el().ime_cursor();
    let _ = App::new(AppSpec::new("ime", (100.0, 60.0), || (), |_, _| el()))
        .on_ime(|_, _, _| false)
        .on_field_menu(|_, _, _| {});

    let board = crate::clipboard::memory();
    let mut rt = Runtime::new(
        EditState {
            body: TextEdit::new("hello"),
        },
        |s: &EditState, _: &mut Cx<EditState>| {
            text_input(&s.body, TextStyle::new(14.0, 400.0))
                .key("field")
                .size(200.0, 40.0)
                .on_edit(|s: &mut EditState| &mut s.body)
        },
        (240.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.use_clipboard(&board);
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("field", false));
    rt.frame(1.0 / 60.0);

    // Typing, Cmd+A, Cmd+C, and IME commit dispatch identically through EDIT_HOOK.
    rt.key(KeyEvent {
        key: Key::Text("!".into()),
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.body.text, "hello!");

    rt.ime(Ime::Commit(" world".into()));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.body.text, "hello! world");

    let cmd = Mods {
        cmd: true,
        ..Mods::default()
    };
    rt.key(KeyEvent {
        key: Key::Command('a'),
        mods: cmd,
    });
    rt.key(KeyEvent {
        key: Key::Command('c'),
        mods: cmd,
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        board.text().as_deref().map(String::as_str),
        Some("hello! world"),
        "Cmd+A / Cmd+C in text_input must copy via EDIT_HOOK"
    );

    // Right-click opens field_menu via EDIT_HOOK.
    let (fx, fy) = rt.find("field").expect("field rect");
    rt.secondary_down(fx, fy);
    rt.secondary_up(fx, fy);
    rt.frame(1.0 / 60.0);
    assert!(
        rt.popup_menu().is_some(),
        "secondary click on text_input must open field_menu via EDIT_HOOK"
    );
}

#[test]
fn selection_and_image_menu_constructors_register_hook_and_dispatch_identically() {
    use crate::{ImageCache, ImageMenu, Key, KeyEvent, Mods, col, text};

    let _ = text("selectable").selectable(true);
    let _ = col().selection_group(true);
    assert!(
        selection().is_some(),
        "El::selectable / El::selection_group must register SELECTION_HOOK"
    );

    let cache = ImageCache::new(Arc::new(|| {}));
    let rgba: Vec<u8> = (0..16u8).flat_map(|i| [i * 15, 255 - i * 15, 42, 255]).collect();
    let img = cache.rgba(4, 4, rgba);
    img.wait().expect("decoded test image");
    let _ = el().image_menu(ImageMenu::new(&img));

    let board = crate::clipboard::memory();
    let mut rt = Runtime::new(
        img,
        |image: &crate::Image, _: &mut Cx<crate::Image>| {
            col()
                .selection_group(true)
                .size(240.0, 120.0)
                .child(
                    text("alpha beta")
                        .key("copy-me")
                        .font(TextStyle::new(14.0, 400.0))
                        .selectable(true),
                )
                .child(
                    el().key("photo")
                        .size(40.0, 40.0)
                        .image_menu(ImageMenu::new(image)),
                )
        },
        (240.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.use_clipboard(&board);
    rt.frame(0.0);

    // Programmatic selection + Cmd+C dispatches through SELECTION_HOOK.
    rt.update(|_, tx| tx.select_text("copy-me", 0..5));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.selected_text().as_deref(), Some("alpha"));

    rt.key(KeyEvent {
        key: Key::Command('c'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        board.text().as_deref().map(String::as_str),
        Some("alpha"),
        "Cmd+C on selectable text must copy via SELECTION_HOOK"
    );

    // Right-click on opted-in image opens ImageMenu via SELECTION_HOOK.
    let (px, py) = rt.find("photo").expect("photo rect");
    rt.secondary_down(px, py);
    rt.secondary_up(px, py);
    rt.frame(1.0 / 60.0);
    assert!(
        rt.popup_menu().is_some(),
        "secondary click on El::image_menu must open image menu via SELECTION_HOOK"
    );
}

#[test]
fn grid_constructors_register_grid_hook_and_paint_and_expose_a11y_identically() {
    let row = Rc::new(GridRow::new(
        "term row",
        Vec::new(),
        TextStyle::new(13.0, 400.0),
    ));
    assert!(
        super::grid().is_some(),
        "GridRow::new / grid() must register GRID_HOOK"
    );

    let mut rt = Runtime::new(
        row,
        |r: &Rc<GridRow>, _: &mut Cx<Rc<GridRow>>| {
            grid(12, 8.0, 16.0, vec![Rc::clone(r)])
                .key("term")
                .grid_caret(2, 0)
                .size(96.0, 32.0)
        },
        (120.0, 48.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(
        !rt.instances.is_empty(),
        "grid() must emit glyph instances via GRID_HOOK"
    );

    rt.a11y_activate("GridHookTest");
    rt.frame(1.0 / 60.0);
    let update = rt.a11y_update().expect("initial a11y update");
    assert!(
        update
            .nodes
            .iter()
            .any(|(_, node)| node.value().is_some_and(|v| v.contains("term row"))),
        "a11y tree must emit grid row text runs via GRID_HOOK"
    );
}

#[test]
fn virtual_constructors_register_virtual_hook_and_mount_window_identically() {
    use crate::{GrowthSpec, ScrollSpec, col, text};

    let mut rt = Runtime::new(
        200usize,
        |&count: &usize, _: &mut Cx<usize>| {
            col()
                .key("scroll")
                .size(200.0, 120.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    col()
                        .key("rows")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .virtual_rows(
                            count,
                            24.0,
                            |_: &usize, i| format!("row-{i}").into(),
                            |_: &usize, i| text(format!("item {i}")).h(24.0),
                        ),
                )
        },
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(
        virtuals().is_some(),
        "El::virtual_rows / El::virtualize must register VIRTUAL_HOOK"
    );
    assert!(
        rt.find("row-0").is_some(),
        "virtual_rows must mount visible rows via VIRTUAL_HOOK"
    );
    assert!(
        rt.find("row-199").is_none(),
        "virtual_rows must cull far offscreen rows via VIRTUAL_HOOK"
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn overlay_constructors_register_overlay_hook_and_drain_pending_overlays() {
    use crate::overlay::runtime_hooks::{
        has_pending_overlays, overlay, overlay_registered, take_pending_overlays,
    };
    use crate::{App, AppSpec, OverlaySpec};

    // Process-global OnceLock may already be populated by sibling tests; verify each entrypoint
    // leaves OVERLAY_HOOK registered and dispatches pending queues identically.
    let mut app = App::new(AppSpec::new(
        "overlay-hook",
        (200.0, 120.0),
        || (),
        |_, _| el(),
    ));
    let app_handle = app.handle();

    let _spec = OverlaySpec::new("spec-only", (80.0, 32.0), |_: &(), _| el());
    assert!(
        overlay().is_some() && overlay_registered(),
        "OverlaySpec::new must leave OVERLAY_HOOK registered"
    );

    let _handle = app_handle.overlay(|| {
        (
            OverlaySpec::new("queued-hud", (120.0, 40.0), |_: &usize, _| el()),
            7usize,
        )
    });
    assert!(
        overlay().is_some() && has_pending_overlays(&app.shared.core),
        "AppHandle::overlay must leave OVERLAY_HOOK registered and enqueue pending builders"
    );

    let defaults = crate::overlay::OverlayDefaults::from_spec(
        &app.spec,
        crate::overlay::AppOverlayDefaults::default(),
        None,
        crate::PrewarmEffects::NONE,
        None,
    );
    let drained = take_pending_overlays(&app.shared.core, &defaults);
    assert_eq!(
        drained.len(),
        1,
        "take_pending_overlays must build and return queued overlays via OVERLAY_HOOK"
    );
    assert!(
        !has_pending_overlays(&app.shared.core),
        "draining via take_pending_overlays must empty the queue"
    );
    assert!(
        take_pending_overlays(&app.shared.core, &defaults).is_empty(),
        "subsequent take_pending_overlays must return empty"
    );

    let _direct = app.overlay(
        OverlaySpec::new("direct-hud", (100.0, 32.0), |_: &(), _| el()),
        (),
    );
    assert!(
        overlay().is_some() && app.overlays.len() == 1,
        "App::overlay must leave OVERLAY_HOOK registered and enqueue the overlay host"
    );
}
#[cfg(not(target_arch = "wasm32"))]
#[test]
#[ignore = "invoked in a fresh child process by plain_text_runtime_frame_does_not_register_shell_hooks"]
fn plain_text_runtime_frame_shell_hooks_child() {
    use crate::{App, AppSpec, text};

    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| el().size(200.0, 80.0).child(text("Hello")),
        (200.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let app = App::new(AppSpec::new("plain", (200.0, 80.0), || (), |_, _| text("Hello")));
    let wake = Arc::new(|| {});
    let mut client = crate::clipboard::Client::default();
    client.connect(wake.clone());
    client.flush_core(rt.core_mut());
    assert!(!client.receive_core(rt.core_mut()));
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    let mut popup = crate::popup_menu::Presenter::new(wake.clone());
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    let mut file_dialog = crate::file_dialog::Presenter::new(wake.clone());
    let mut menus = crate::native_menu::MenuGuard::attach(&app.shared, true);
    let shortcuts = crate::shortcuts::Guard::attach(&app.shared, wake.clone(), true, false);
    menus.drain();
    shortcuts.drain();
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    assert!(!file_dialog.answer_core(rt.core_mut()));
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    assert!(!crate::share::show_in_window(rt.core_mut(), None, || wake.clone()));
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    drop((popup.dismiss(), file_dialog));
    drop((menus, shortcuts));

    assert!(!crate::clipboard::clipboard_hook_registered(), "plain text frame must not register CLIPBOARD_HOOK");
    assert!(!crate::clipboard::watch::clipboard_watch_hook_registered(), "plain text frame must not register CLIPBOARD_WATCH_HOOK");
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    assert!(!crate::popup_menu::popup_menu_hook_registered(), "plain text frame must not register POPUP_MENU_HOOK");
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    assert!(!crate::file_dialog::file_dialog_hook_registered(), "plain text frame must not register FILE_DIALOG_HOOK");
    assert!(!crate::native_menu::native_menu_hook_registered(), "plain text frame must not register NATIVE_MENU_HOOK");
    assert!(!crate::shortcuts::shortcuts_hook_registered(), "plain text frame must not register SHORTCUTS_HOOK");
    assert!(!share_registered(), "plain text frame must not register SHARE_HOOK");
    assert!(!user_presence_registered(), "plain text frame must not register USER_PRESENCE_HOOK");
    assert!(!crate::drag_out::drag_out_hook_registered(), "plain text frame must not register DRAG_OUT_HOOK");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn plain_text_runtime_frame_does_not_register_shell_hooks() {
    let exe = std::env::current_exe().expect("test binary path");
    let out = std::process::Command::new(exe)
        .args([
            "--exact",
            "runtime::hooks::tests::plain_text_runtime_frame_shell_hooks_child",
            "--ignored",
            "--nocapture",
        ])
        .output()
        .expect("spawn isolated hook probe");
    assert!(
        out.status.success(),
        "isolated shell-hook non-registration check failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

#[test]
fn shell_service_builders_and_tx_apis_register_hooks() {
    use crate::{
        AboutPanel, App, AppSpec, FileDialogs, MenuItem, PhotoPickerOptions, Share,
        UserPresenceOptions,
    };

    let app = App::new(AppSpec::new("shell-hooks", (120.0, 80.0), || (), |_, _| el()))
        .on_clipboard_change(|_, _| {})
        .menu_item(MenuItem::new("Refresh", |_, _| {}))
        .global_shortcut("ctrl+shift+k", |_, _| {});
    #[cfg(not(target_arch = "wasm32"))]
    assert!(crate::clipboard::watch::clipboard_watch_hook_registered(), "App::on_clipboard_change must register CLIPBOARD_WATCH_HOOK");
    let _ = AboutPanel::new();
    let _ = app.handle().take_menu_errors();
    let _ = app.handle().take_shortcut_errors();
    assert!(crate::native_menu::native_menu_hook_registered(), "App::menu_item / MenuItem must register NATIVE_MENU_HOOK");
    assert!(crate::shortcuts::shortcuts_hook_registered(), "App::global_shortcut must register SHORTCUTS_HOOK");

    let _ = FileDialogs::scripted([]);
    let _ = PhotoPickerOptions::new();
    let mut rt = Runtime::new((), |_: &(), _: &mut Cx<()>| el().key("root").size(80.0, 40.0), (80.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| {
        tx.share(Share::new().text("hello"), "root", |_: &mut (), _, _| {});
        tx.request_user_presence(UserPresenceOptions::new("Unlock"), |_: &mut (), _, _| {});
        tx.pick_photos(PhotoPickerOptions::new(), |_: &mut (), _, _| {});
    });
    assert!(share_registered(), "Share::new / Tx::share must register SHARE_HOOK");
    assert!(user_presence_registered(), "UserPresenceOptions / Tx::request_user_presence must register USER_PRESENCE_HOOK");
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    assert!(crate::file_dialog::file_dialog_hook_registered(), "FileDialogs::scripted / Tx::pick_photos must register FILE_DIALOG_HOOK");
}
