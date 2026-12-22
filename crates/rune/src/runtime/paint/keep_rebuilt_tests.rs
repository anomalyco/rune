#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use super::*;
use crate::{
    Color, Cx, El, Env, Icon, ImageFilter, Key, KeyEvent, LoopSpec, Pixels, Runtime, Shape,
    SurfaceFit, TextEdit, TextStyle, canvas, col, el, icon, row, text, text_input,
};

static ICON_A: Icon = Icon {
    name: "keep-rebuilt-a",
    view: 24.0,
    body: r#"<path d="M4 4h16v16H4z" fill="currentColor"/>"#,
};

static ICON_B: Icon = Icon {
    name: "keep-rebuilt-b",
    view: 24.0,
    body: r#"<path d="M12 3l9 18H3z" fill="currentColor"/>"#,
};

fn solid_pixels(w: u32, h: u32, rgba: [u8; 4]) -> Pixels {
    let px = Pixels::new();
    px.set(w, h, rgba.repeat((w * h) as usize));
    px
}

fn idx_of<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node with key {key:?}"))
}

fn assert_paint_matches<S: 'static>(copy: &Runtime<S>, fresh: &Runtime<S>, label: &str) {
    assert_eq!(
        bytemuck::cast_slice::<Instance, u8>(&copy.core().instances),
        bytemuck::cast_slice::<Instance, u8>(&fresh.core().instances),
        "{label}: instances differ",
    );
    assert_eq!(copy.core().marks, fresh.core().marks, "{label}: marks differ");
    assert_eq!(copy.core().hit.hits, fresh.core().hit.hits, "{label}: hits differ");
    assert_eq!(copy.core().hit.wheel_hits, fresh.core().hit.wheel_hits, "{label}: wheel_hits differ");
    assert_eq!(copy.core().hit.overlay_hits, fresh.core().hit.overlay_hits, "{label}: overlay_hits differ");
    assert_eq!(copy.core().hit.help_hits, fresh.core().hit.help_hits, "{label}: help_hits differ");
    assert_eq!(copy.core().hit.drop_hits, fresh.core().hit.drop_hits, "{label}: drop_hits differ");
    assert_eq!(copy.core().paint.drawn, fresh.core().paint.drawn, "{label}: drawn rects differ");
}

#[test]
fn paint_keep_copies_rebuilt_unchanged_nodes_without_memo() {
    #[derive(Clone)]
    struct State {
        counter: usize,
        img: Pixels,
        shape: Shape,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(13.0, 500.0);
        // Rebuilt every view run with no `memo`: toolbar chrome with closures, hover/focus/press
        // styles, tooltips, icons, pixels, shared shape, and truncated + plain text.
        let toolbar = row()
            .key("toolbar")
            .w_full()
            .h(36.0)
            .padding(4.0)
            .gap(6.0)
            .fill(Color { r: 0.14, g: 0.15, b: 0.18, a: 1.0 })
            .child(
                row()
                    .key("btn_save")
                    .size(64.0, 28.0)
                    .radius(4.0)
                    .fill(Color { r: 0.22, g: 0.24, b: 0.28, a: 1.0 })
                    .hover(Color { r: 1.0, g: 1.0, b: 1.0, a: 0.1 })
                    .press_scale(0.97)
                    .focus_ring(2.0, 1.0, Color::WHITE)
                    .help("Save document")
                    .on_press(|s: &mut State| {
                        s.counter += 1;
                    })
                    .child(icon(&ICON_A, 14.0).key("btn_icon").color(Color::WHITE))
                    .child(text("Save").key("btn_label").font(style).color(Color::WHITE)),
            )
            .child(
                el().key("thumb")
                    .size(20.0, 20.0)
                    .pixels(&s.img)
                    .pixels_tint(Color::WHITE),
            )
            .child(
                text("A deliberately long toolbar title that truncates cleanly")
                    .key("trunc_title")
                    .w(90.0)
                    .font(style)
                    .color(Color::WHITE)
                    .truncate(),
            );

        let body = row()
            .key("body")
            .w_full()
            .h(60.0)
            .child(
                text(format!("Count: {}", s.counter))
                    .key("counter_text")
                    .font(style)
                    .color(Color::WHITE),
            )
            // Freshly cloned `Shape` builds a new `Rc<Shape>` each view run, so it must repaint.
            .child(canvas(s.shape.clone()).key("badge_shape").size(20.0, 20.0));

        let status = row()
            .key("status")
            .w_full()
            .h(24.0)
            .fill(Color { r: 0.10, g: 0.11, b: 0.13, a: 1.0 })
            .child(text("Ready").key("status_text").font(style).color(Color::WHITE));

        col()
            .key("root")
            .w_full()
            .h_full()
            .child(toolbar)
            .child(body)
            .child(status)
    }

    let make = || {
        let state = State {
            counter: 0,
            img: solid_pixels(8, 8, [60, 140, 220, 255]),
            shape: Shape::new().rect([2.0, 2.0, 16.0, 16.0], Color { r: 0.9, g: 0.5, b: 0.2, a: 1.0 }),
        };
        Runtime::new(state, view, (360.0, 140.0), Env::new(true, 2.0))
    };

    let (mut strict, mut copy, mut fresh) = (make(), make(), make());
    #[cfg(debug_assertions)]
    strict.set_paint_keep_strict(true);
    copy.core_mut().paint.keep.or_insert().force_copy = true;

    let dt = 1.0 / 60.0;
    for rt in [&mut strict, &mut copy, &mut fresh] {
        rt.frame(0.0);
    }

    let toolbar_epoch0 = strict.core().tree.nodes[idx_of(&strict, "toolbar")].epoch;
    let status_epoch0 = strict.core().tree.nodes[idx_of(&strict, "status")].epoch;
    let counter_epoch0 = strict.core().tree.nodes[idx_of(&strict, "counter_text")].epoch;


    // Trigger a full view rebuild by mutating only `counter`.
    for rt in [&mut strict, &mut copy, &mut fresh] {
        rt.update(|s, tx| {
            s.counter = 1;
            tx.instant();
        });
    }
    let commits_before = strict.stats.commits;
    strict.frame(dt);
    copy.frame(dt);
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    fresh.frame(dt);

    assert_eq!(strict.stats.commits, commits_before + 1, "view must have rebuilt");
    assert!(strict.core().paint.keep.or_init().on, "PaintKeep must be active on rebuild frame");
    #[cfg(debug_assertions)]
    assert_eq!(strict.core().paint.keep.or_init().check_mismatches, 0, "strict debug check must pass with zero mismatches");

    // Unchanged rebuilt subtrees must keep their epochs and be clean & copied.
    assert_eq!(
        strict.core().tree.nodes[idx_of(&strict, "toolbar")].epoch,
        toolbar_epoch0,
        "rebuilt unchanged toolbar must preserve its epoch",
    );
    assert_eq!(
        strict.core().tree.nodes[idx_of(&strict, "status")].epoch,
        status_epoch0,
        "rebuilt unchanged status bar must preserve its epoch",
    );
    assert_ne!(
        strict.core().tree.nodes[idx_of(&strict, "counter_text")].epoch,
        counter_epoch0,
        "changed counter text must get a new epoch",
    );

    for k in ["toolbar", "btn_save", "btn_icon", "btn_label", "thumb", "trunc_title", "status", "status_text"] {
        let i = idx_of(&strict, k);
        assert!(strict.core().paint.keep.or_init().scan_flag(i, SCAN_CLEAN), "rebuilt unchanged node {k:?} must be clean");
    }
    assert!(!strict.core().paint.keep.or_init().scan_flag(idx_of(&strict, "badge_shape"), SCAN_CLEAN), "freshly allocated Shape must repaint");
    assert!(!strict.core().paint.keep.or_init().scan_flag(idx_of(&strict, "counter_text"), SCAN_CLEAN), "changed counter_text must repaint");
    assert!(!strict.core().paint.keep.or_init().scan_flag(idx_of(&strict, "body"), SCAN_CLEAN), "parent of changed node must repaint");

    let toolbar_i = idx_of(&strict, "toolbar");
    let toolbar_len = strict.core().paint.keep.or_init().end[toolbar_i] as usize - toolbar_i;
    let status_i = idx_of(&strict, "status");
    let status_len = strict.core().paint.keep.or_init().end[status_i] as usize - status_i;
    assert_eq!(
        copy.core().paint.keep.or_init().last_kept,
        toolbar_len + status_len,
        "toolbar and status subtrees must both be copied without repainting",
    );
    assert_paint_matches(&copy, &fresh, "rebuilt unchanged chrome");
}

#[test]
fn paint_keep_repaints_rebuilt_nodes_on_every_change_kind() {
    struct State {
        // Style
        fill: Color,
        border_w: f32,
        radius: f32,
        opacity: f32,
        pad: f32,
        // Text
        label: String,
        text_color: Color,
        font_size: f32,
        // Children
        extra_child: bool,
        swap_children: bool,
        // Hover/focus/active style & handlers
        hover_fill: Color,
        has_press: bool,
        has_help: bool,
        // Transform
        offset_x: f32,
        rotate: f32,
        scale: f32,
        // Animation
        spinning: bool,
        // Image & icon
        img: Pixels,
        img_tint: Color,
        img_fit: SurfaceFit,
        img_filter: ImageFilter,
        use_icon_b: bool,
        icon_turn: f32,
        // Layout
        box_w: f32,
        spacer_h: f32,
        // Input
        edit: TextEdit,
    }

    impl State {
        fn initial(img: Pixels) -> Self {
            Self {
                fill: Color { r: 0.2, g: 0.3, b: 0.5, a: 1.0 },
                border_w: 1.0,
                radius: 4.0,
                opacity: 1.0,
                pad: 4.0,
                label: "Alpha".to_owned(),
                text_color: Color::WHITE,
                font_size: 13.0,
                extra_child: false,
                swap_children: false,
                hover_fill: Color { r: 0.3, g: 0.4, b: 0.6, a: 1.0 },
                has_press: true,
                has_help: false,
                offset_x: 0.0,
                rotate: 0.0,
                scale: 1.0,
                spinning: false,
                img,
                img_tint: Color::WHITE,
                img_fit: SurfaceFit::Fill,
                img_filter: ImageFilter::Linear,
                use_icon_b: false,
                icon_turn: 0.0,
                box_w: 80.0,
                spacer_h: 4.0,
                edit: TextEdit::new("hi"),
            }
        }
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut style_box = el()
            .key("style_box")
            .size(s.box_w, 24.0)
            .padding(s.pad)
            .fill(s.fill)
            .border(s.border_w, Color::WHITE)
            .radius(s.radius)
            .opacity(s.opacity);
        if s.spinning {
            style_box = style_box.looping(LoopSpec::rotation(1.0));
        }

        let txt = text(&s.label)
            .key("txt")
            .font(TextStyle::new(s.font_size, 400.0))
            .color(s.text_color);

        let c1 = el().key("c1").size(10.0, 10.0).fill(Color::WHITE);
        let c2 = el().key("c2").size(10.0, 10.0).fill(Color::BLACK);
        let mut group = row().key("group").gap(2.0);
        if s.swap_children {
            group = group.child(c2).child(c1);
        } else {
            group = group.child(c1).child(c2);
        }
        if s.extra_child {
            group = group.child(el().key("c3").size(10.0, 10.0).fill(Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 }));
        }

        let mut btn = el()
            .key("btn")
            .label("Action")
            .size(48.0, 22.0)
            .fill(Color { r: 0.25, g: 0.25, b: 0.3, a: 1.0 })
            .hover_fill(s.hover_fill)
            .focusable(true)
            .focus_ring(1.0, 1.0, Color::WHITE);
        if s.has_press {
            btn = btn.on_press(|_: &mut State| {});
        }
        if s.has_help {
            btn = btn.help("Button tip");
        }

        let xform = el()
            .key("xform")
            .size(20.0, 20.0)
            .fill(Color { r: 0.8, g: 0.3, b: 0.3, a: 1.0 })
            .offset(s.offset_x, 0.0)
            .rotate(s.rotate)
            .scale(s.scale);

        let pic = el()
            .key("pic")
            .size(20.0, 20.0)
            .pixels_fit(&s.img, s.img_fit)
            .pixels_tint(s.img_tint)
            .image_filter(s.img_filter);

        let ic = icon(if s.use_icon_b { &ICON_B } else { &ICON_A }, 16.0)
            .key("ic")
            .color(Color::WHITE)
            .icon_rotation(s.icon_turn);

        let anchor = col()
            .key("steady_anchor")
            .size(90.0, 24.0)
            .fill(Color { r: 0.12, g: 0.14, b: 0.16, a: 1.0 })
            .child(text("Anchor").key("anchor_txt").color(Color::WHITE));

        let moved_box = el()
            .key("moved_box")
            .size(40.0, 16.0)
            .fill(Color { r: 0.4, g: 0.7, b: 0.4, a: 1.0 });

        let field = text_input(&s.edit, TextStyle::new(12.0, 400.0))
            .key("field")
            .size(80.0, 22.0);

        col()
            .key("root")
            .w_full()
            .h_full()
            .gap(4.0)
            .child(anchor)
            .child(style_box)
            .child(txt)
            .child(group)
            .child(btn)
            .child(xform)
            .child(pic)
            .child(ic)
            .child(el().key("spacer").size(10.0, s.spacer_h))
            .child(moved_box)
            .child(field)
    }

    let make = || {
        let img = solid_pixels(8, 8, [40, 200, 120, 255]);
        Runtime::new(State::initial(img), view, (320.0, 360.0), Env::new(true, 1.0))
    };

    let (mut strict, mut copy, mut fresh) = (make(), make(), make());
    #[cfg(debug_assertions)]
    strict.set_paint_keep_strict(true);
    copy.core_mut().paint.keep.or_insert().force_copy = true;

    let dt = 1.0 / 60.0;
    for rt in [&mut strict, &mut copy, &mut fresh] {
        rt.frame(0.0);
    }

    let mut step_and_check = |label: &str, changed_key: &str, expect_anchor_clean: bool, mutate: &dyn Fn(&mut State)| {
        for rt in [&mut strict, &mut copy, &mut fresh] {
            rt.update(|s, tx| {
                mutate(s);
                tx.instant();
            });
        }
        strict.frame(dt);
        copy.frame(dt);
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        fresh.frame(dt);

        #[cfg(debug_assertions)]
        assert_eq!(strict.core().paint.keep.or_init().check_mismatches, 0, "{label}: strict check mismatch");
        assert_paint_matches(&copy, &fresh, label);
        if strict.core().paint.keep.or_init().on {
            assert!(
                !strict.core().paint.keep.or_init().scan_flag(idx_of(&strict, changed_key), SCAN_CLEAN),
                "{label}: changed node {changed_key:?} must repaint",
            );
            if expect_anchor_clean {
                assert!(
                    strict.core().paint.keep.or_init().scan_flag(idx_of(&strict, "steady_anchor"), SCAN_CLEAN),
                    "{label}: untouched steady_anchor must stay clean",
                );
            }
        }
    };

    // Style mutations
    step_and_check("fill", "style_box", true, &|s| s.fill = Color { r: 0.9, g: 0.2, b: 0.2, a: 1.0 });
    step_and_check("border", "style_box", true, &|s| s.border_w = 2.0);
    step_and_check("radius", "style_box", true, &|s| s.radius = 10.0);
    step_and_check("opacity", "style_box", true, &|s| s.opacity = 0.6);
    step_and_check("padding/inset", "style_box", true, &|s| s.pad = 8.0);
    // Text mutations
    step_and_check("text content", "txt", true, &|s| s.label = "Beta".to_owned());
    step_and_check("text color", "txt", true, &|s| s.text_color = Color { r: 0.2, g: 0.9, b: 0.5, a: 1.0 });
    step_and_check("font size", "txt", true, &|s| s.font_size = 16.0);
    // Children mutations
    step_and_check("add child", "group", true, &|s| s.extra_child = true);
    step_and_check("swap children", "group", true, &|s| s.swap_children = true);
    step_and_check("remove child", "group", true, &|s| s.extra_child = false);
    // Hover / handler mutations
    step_and_check("hover_fill", "btn", true, &|s| s.hover_fill = Color { r: 0.8, g: 0.7, b: 0.2, a: 1.0 });
    step_and_check("remove on_press", "btn", true, &|s| s.has_press = false);
    step_and_check("add help", "btn", true, &|s| s.has_help = true);
    // Transform mutations
    step_and_check("offset", "xform", true, &|s| s.offset_x = 12.0);
    step_and_check("rotate", "xform", true, &|s| s.rotate = 0.4);
    step_and_check("scale", "xform", true, &|s| s.scale = 1.25);
    // Animation mutation
    step_and_check("looping on", "style_box", true, &|s| s.spinning = true);
    step_and_check("looping off", "style_box", true, &|s| s.spinning = false);
    // Image & icon mutations
    step_and_check("pixels swap", "pic", true, &|s| s.img = solid_pixels(8, 8, [220, 40, 40, 255]));
    step_and_check("pixels tint", "pic", true, &|s| s.img_tint = Color { r: 1.0, g: 0.8, b: 0.2, a: 1.0 });
    step_and_check("pixels fit", "pic", true, &|s| s.img_fit = SurfaceFit::Fit);
    step_and_check("image filter", "pic", true, &|s| s.img_filter = ImageFilter::Nearest);
    step_and_check("icon swap", "ic", true, &|s| s.use_icon_b = true);
    step_and_check("icon rotation", "ic", true, &|s| s.icon_turn = 0.5);
    // Layout mutations (size and position)
    step_and_check("size change", "style_box", true, &|s| s.box_w = 120.0);
    step_and_check("position shift", "moved_box", true, &|s| s.spacer_h = 20.0);

    // In-place Pixels mutation (same Arc, bumped pixel generation) must repaint `pic`.
    for rt in [&mut strict, &mut copy, &mut fresh] {
        rt.state.img.set(8, 8, [10, 10, 240, 255].repeat(64));
        rt.invalidate();
    }
    strict.frame(dt);
    copy.frame(dt);
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    fresh.frame(dt);
    #[cfg(debug_assertions)]
    assert_eq!(strict.core().paint.keep.or_init().check_mismatches, 0, "in-place pixels: strict check mismatch");
    assert_paint_matches(&copy, &fresh, "in-place pixels");

    // Pointer hover + press on `btn` must repaint `btn` while keeping `steady_anchor` clean.
    let btn_rect = strict.core().paint.drawn[idx_of(&strict, "btn")];
    let (bx, by) = ((btn_rect[0] + btn_rect[2]) * 0.5, (btn_rect[1] + btn_rect[3]) * 0.5);
    for rt in [&mut strict, &mut copy, &mut fresh] {
        rt.pointer_move(bx, by);
    }
    strict.frame(dt);
    copy.frame(dt);
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    fresh.frame(dt);
    #[cfg(debug_assertions)]
    assert_eq!(strict.core().paint.keep.or_init().check_mismatches, 0, "pointer hover: strict check mismatch");
    assert_paint_matches(&copy, &fresh, "pointer hover");

    for rt in [&mut strict, &mut copy, &mut fresh] {
        rt.pointer_down(bx, by);
    }
    strict.frame(dt);
    copy.frame(dt);
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    fresh.frame(dt);
    #[cfg(debug_assertions)]
    assert_eq!(strict.core().paint.keep.or_init().check_mismatches, 0, "pointer press: strict check mismatch");
    assert_paint_matches(&copy, &fresh, "pointer press");

    // Keyboard focus change must repaint cleanly.
    for rt in [&mut strict, &mut copy, &mut fresh] {
        rt.key(KeyEvent { key: Key::Tab, mods: Default::default() });
    }
    strict.frame(dt);
    copy.frame(dt);
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    fresh.frame(dt);
    #[cfg(debug_assertions)]
    assert_eq!(strict.core().paint.keep.or_init().check_mismatches, 0, "keyboard focus: strict check mismatch");
    assert_paint_matches(&copy, &fresh, "keyboard focus");

    // Window resize keeps PaintKeep active and repaints cleanly with bit-exact parity.
    for rt in [&mut strict, &mut copy, &mut fresh] {
        rt.set_viewport((400.0, 360.0), 1.0);
    }
    strict.frame(dt);
    copy.frame(dt);
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    fresh.frame(dt);
    assert!(strict.core().paint.keep.or_init().on, "PaintKeep must stay on across resize");
    #[cfg(debug_assertions)]
    {
        assert_eq!(strict.core().paint.keep.or_init().check_mismatches, 0, "resize: strict check mismatch");
        assert_eq!(strict.core().paint.keep.or_init().verify_mismatches, 0, "resize: strict verify mismatch");
    }
    assert_paint_matches(&copy, &fresh, "resize");
}

#[test]
fn scoped_focus_invalidation_keeps_unrelated_subtrees_and_repaints_all_focus_dependents() {
    #[derive(Clone)]
    struct State {
        show_a: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let blue = Color { r: 0.1, g: 0.3, b: 0.9, a: 1.0 };
        let dim = Color { r: 0.2, g: 0.2, b: 0.2, a: 1.0 };
        let card = Color { r: 0.35, g: 0.35, b: 0.35, a: 1.0 };
        let sidebar = col()
            .key("sidebar")
            .size(80.0, 200.0)
            .fill(dim)
            .child(el().key("side-a").size(60.0, 20.0).fill(card))
            .child(el().key("side-b").size(60.0, 20.0).fill(card));
        let mut wrap = col()
            .key("wrap")
            .size(120.0, 40.0)
            .fill(dim)
            .focus_within_ring(2.0, 1.0, Color::WHITE)
            .focus_within_flat();
        if s.show_a {
            wrap = wrap.child(el().key("btn-a").size(80.0, 24.0).fill(card).focusable(true));
        }
        let btn_b = col()
            .key("btn-b")
            .size(80.0, 24.0)
            .focusable(true)
            .no_focus_ring()
            .child(
                el().key("btn-b-inner")
                    .size(60.0, 18.0)
                    .border(1.0, dim)
                    .focus_border(Color::WHITE)
                    .focus_fill(blue),
            );
        let remote = el()
            .key("remote-ring")
            .size(30.0, 20.0)
            .fill(dim)
            .focus_ring_for("btn-b", 2.0, 1.0, Color::WHITE);
        let group_box = row()
            .key("gbox")
            .size(120.0, 30.0)
            .child(el().key("btn-c").size(60.0, 24.0).fill(card).focusable(true))
            .child(
                el().key("group-mark")
                    .size(20.0, 20.0)
                    .fill(Color::WHITE)
                    .group_opacity(0.2, 1.0)
                    .group_focus_within("gbox"),
            );
        row()
            .size(320.0, 220.0)
            .child(sidebar)
            .child(col().key("main").child(wrap).child(btn_b).child(remote).child(group_box))
    }

    let dt = 1.0 / 60.0;
    let init = State { show_a: true };
    let mut strict = Runtime::new(init.clone(), view, (320.0, 220.0), Env::new(true, 1.0));
    let mut copy = Runtime::new(init.clone(), view, (320.0, 220.0), Env::new(true, 1.0));
    let mut fresh = Runtime::new(init, view, (320.0, 220.0), Env::new(true, 1.0));
    copy.core_mut().paint.keep.or_insert().force_copy = true;
    for rt in [&mut strict, &mut copy, &mut fresh] {
        rt.frame(0.0);
        rt.frame(dt);
    }

    let check_step = |strict: &mut Runtime<State>, copy: &mut Runtime<State>, fresh: &mut Runtime<State>, label: &str| {
        strict.frame(dt);
        copy.frame(dt);
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        fresh.frame(dt);
        let side_i = idx_of(strict, "sidebar");
        assert!(strict.core().paint.keep.or_init().on, "{label}: PaintKeep must stay enabled across focus change");
        assert!(strict.core().paint.keep.or_init().scan_flag(side_i, SCAN_CLEAN), "{label}: unrelated sidebar subtree must stay clean");
        #[cfg(debug_assertions)]
        assert_eq!(strict.core().paint.keep.or_init().check_mismatches, 0, "{label}: strict check mismatch");
        assert_paint_matches(copy, fresh, label);
    };

    for label in ["tab to btn-a (default ring + focus_within)", "tab to btn-b (descendant focus_fill/border + ring_for)", "tab to btn-c (group_focus_within)", "tab wraps to btn-a"] {
        let prev = strict.core().kbd.focus.path().map(str::to_owned);
        for rt in [&mut strict, &mut copy, &mut fresh] {
            rt.key(KeyEvent { key: Key::Tab, mods: Default::default() });
        }
        check_step(&mut strict, &mut copy, &mut fresh, label);
        assert_ne!(strict.core().kbd.focus.path(), prev.as_deref(), "{label}: focus should move");
    }

    // Clicking btn-b switches keyboard modality flags without wiping unrelated subtrees.
    let br = strict.core().paint.drawn[idx_of(&strict, "btn-b")];
    let (bx, by) = ((br[0] + br[2]) * 0.5, (br[1] + br[3]) * 0.5);
    for rt in [&mut strict, &mut copy, &mut fresh] {
        rt.pointer_down(bx, by);
        rt.pointer_up(bx, by);
    }
    check_step(&mut strict, &mut copy, &mut fresh, "pointer click modality flip");

    // Focus btn-a again and unmount it so prev_focus no longer exists in tree.nodes (prefix-peel).
    for step in 0..4 {
        if strict.core().kbd.focus.path().is_some_and(|p| p.ends_with("btn-a")) {
            break;
        }
        for rt in [&mut strict, &mut copy, &mut fresh] {
            rt.key(KeyEvent { key: Key::Tab, mods: Default::default() });
        }
        check_step(&mut strict, &mut copy, &mut fresh, &format!("refocus btn-a step {step}"));
    }
    assert!(strict.core().kbd.focus.path().is_some_and(|p| p.ends_with("btn-a")));
    for rt in [&mut strict, &mut copy, &mut fresh] {
        rt.update(|s, tx| {
            s.show_a = false;
            tx.instant();
        });
    }
    check_step(&mut strict, &mut copy, &mut fresh, "unmount focused btn-a clears wrap focus_within");
}

#[test]
fn paint_keep_repaints_children_inside_rotated_layer_and_preserves_unturned_drawn() {
    #[derive(Clone)]
    struct State {
        angle: f32,
        tick: u32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .w_full()
            .h_full()
            .items_start()
            .padding(50.0)
            .child(
                el().key("bar")
                    .size(100.0, 20.0)
                    .fill(Color::WHITE)
                    .rotate(s.angle)
                    .child(el().key("dot").size(10.0, 10.0).fill(Color::BLACK)),
            )
            .child(el().key("aside").size(20.0, 20.0).fill(Color::WHITE))
            .child(el().key("ticker").size(10.0, 10.0).opacity(if s.tick % 2 == 0 { 1.0 } else { 0.8 }))
    }

    let make = || Runtime::new(State { angle: 0.0, tick: 0 }, view, (200.0, 200.0), Env::new(true, 1.0));
    let (mut strict, mut copy, mut fresh) = (make(), make(), make());
    #[cfg(debug_assertions)]
    strict.set_paint_keep_strict(true);
    copy.core_mut().paint.keep.or_insert().force_copy = true;
    for rt in [&mut strict, &mut copy, &mut fresh] {
        rt.frame(0.0);
    }

    let dt = 1.0 / 60.0;
    // 0.0 -> 0.4 enters rotation (`turn_index` 0 -> 1); 0.4 -> 0.9 changes angle while reusing
    // `turn_index == 1`; 0.9 -> 0.9 keeps static rotation (`unturned_drawn` must stay populated);
    // 0.9 -> 0.0 -> 0.0 returns upright so `bar` and `dot` can be kept again.
    let steps = [
        (0.4f32, "enter turn"),
        (0.9, "advance turn with same turn_scratch index"),
        (0.9, "static turn retains unturned_drawn"),
        (0.0, "return upright"),
        (0.0, "resting upright resumes keeping"),
    ];
    for (step, &(angle, label)) in steps.iter().enumerate() {
        for rt in [&mut strict, &mut copy, &mut fresh] {
            rt.update(|s, tx| {
                s.angle = angle;
                s.tick = (step + 1) as u32;
                tx.instant();
            });
        }
        strict.frame(dt);
        copy.frame(dt);
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        fresh.frame(dt);

        #[cfg(debug_assertions)]
        assert_eq!(strict.core().paint.keep.or_init().check_mismatches, 0, "{label}: strict mismatch");
        assert_paint_matches(&copy, &fresh, label);
        assert_eq!(
            copy.core().paint.unturned_drawn,
            fresh.core().paint.unturned_drawn,
            "{label}: unturned_drawn differs",
        );
        let dot = idx_of(&copy, "dot");
        assert_eq!(copy.core().paint.keep.or_init().recs[dot].keep(), angle == 0.0, "{label}: dot keep flag");
        if angle != 0.0 {
            assert_ne!(copy.core().paint.unturned_drawn[dot].0, [0.0; 4], "{label}: dot unturned_drawn zeroed");
        }
    }
    assert!(copy.core().paint.keep.or_init().last_kept >= 3, "upright bar, dot, and aside should be kept again");
}

#[test]
fn viewport_resize_keeps_interior_and_repaints_edge_straddling_and_offscreen_scroll_rows() {
    use crate::ScrollSpec;

    struct State {
        tick: u64,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let title_style = TextStyle::new(13.0, 500.0);
        let meta_style = TextStyle::new(12.0, 400.0);
        let bg = Color { r: 0.14, g: 0.16, b: 0.2, a: 1.0 };
        let accent = Color { r: 0.25, g: 0.55, b: 0.95, a: 1.0 };

        // Strictly-interior static card + text: stays clear of both 300 pt and 420 pt edges.
        let interior = col()
            .key("interior")
            .size(140.0, 36.0)
            .fill(bg)
            .child(text("Interior label").key("interior-txt").font(title_style).color(Color::WHITE));

        // Straddles the 300 pt viewport right edge within 3 px (`x = 298..354`): must repaint fresh
        // on resize so newly exposed pixels/glyphs match fresh paint bit-for-bit.
        let edge_box = el()
            .key("edge-straddle")
            .absolute(298.0, 4.0)
            .size(56.0, 28.0)
            .fill(accent)
            .child(text("EdgeText").key("edge-txt").font(meta_style).color(Color::WHITE));

        // Flex bar whose trailing badge shifts horizontally when viewport width oscillates.
        let bar = row()
            .key("flex-bar")
            .w_full()
            .h(28.0)
            .px(8.0)
            .justify_between()
            .center_y()
            .fill(bg)
            .child(text("Left").key("bar-left").font(meta_style).color(Color::WHITE))
            .child(
                el().key("bar-right")
                    .size(44.0, 18.0)
                    .fill(accent)
                    .child(text(format!("T{}", s.tick)).key("bar-tick").font(meta_style).color(Color::WHITE)),
            );

        // Eager clipped scrollport with 120 rows: ~110 rows sit strictly offscreen and exercise
        // both dirty offscreen subtree fast-skip and clean `ShiftMode::Offscreen` reuse.
        let list_rows = (0..120).map(|i| {
            row()
                .key(format!("row-{i}"))
                .w_full()
                .h(24.0)
                .px(10.0)
                .gap(8.0)
                .center_y()
                .fill(Color::WHITE.alpha(if i % 2 == 0 { 0.04 } else { 0.07 }))
                .child(
                    text(format!("Row {i:03} resize parity item"))
                        .font(title_style)
                        .color(Color::WHITE)
                        .grow(1.0)
                        .shrink()
                        .truncate(),
                )
                .child(text(format!("c{i}")).font(meta_style).color(Color::WHITE.alpha(0.7)))
        });
        let scroller = col()
            .key("scroller")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(col().key("rows").w_full().children(list_rows));

        col()
            .key("root")
            .w_full()
            .h_full()
            .child(interior)
            .child(edge_box)
            .child(bar)
            .child(scroller)
    }

    let assert_full_parity = |copy: &Runtime<State>, fresh: &Runtime<State>, label: &str| {
        assert_paint_matches(copy, fresh, label);
        assert_eq!(copy.core().paint.seen, fresh.core().paint.seen, "{label}: seen differs");
        let n = copy.core().tree.nodes.len();
        assert_eq!(n, fresh.core().tree.nodes.len(), "{label}: node count differs");
        for idx in 0..n {
            let ch = &copy.core().paint.inh_scratch[idx];
            let fh = &fresh.core().paint.inh_scratch[idx];
            let cc = copy.core().paint.inh_cold_of(ch);
            let fc = fresh.core().paint.inh_cold_of(fh);
            let ck = inh_keys(ch, copy.core().paint.inh_mod_of(ch), cc, cc.is_default_sans_clip_spill(), copy.core().paint.inh_clips_of(ch));
            let fk = inh_keys(fh, fresh.core().paint.inh_mod_of(fh), fc, fc.is_default_sans_clip_spill(), fresh.core().paint.inh_clips_of(fh));
            assert_eq!(ck, fk, "{label}: inh_scratch[{idx}] differs");
        }
    };

    let dt = 1.0 / 60.0;
    for scale in [1.0f32, 1.5] {
        let make = || Runtime::new(State { tick: 0 }, view, (300.0, 260.0), Env::new(true, scale));
        let (mut strict, mut copy, mut fresh) = (make(), make(), make());
        #[cfg(debug_assertions)]
        strict.set_paint_keep_strict(true);
        copy.core_mut().paint.keep.or_insert().force_copy = true;
        for rt in [&mut strict, &mut copy, &mut fresh] {
            rt.frame(0.0);
        }

        // Exercise widening, narrowing, height change, and repeat oscillation with strict parity.
        let sizes = [
            ((420.0, 260.0), "widen"),
            ((300.0, 260.0), "narrow"),
            ((300.0, 340.0), "taller"),
            ((420.0, 260.0), "widen+shorter"),
            ((300.0, 260.0), "restore"),
        ];
        for (step, &(sz, tag)) in sizes.iter().enumerate() {
            let label = format!("scale={scale} {tag}");
            for rt in [&mut strict, &mut copy, &mut fresh] {
                rt.set_viewport(sz, scale);
                if step == 2 {
                    rt.update(|s, tx| {
                        s.tick += 1;
                        tx.instant();
                    });
                }
            }
            strict.frame(dt);
            copy.frame(dt);
            fresh.core_mut().paint.keep.or_insert().off_once = true;
            fresh.frame(dt);

            assert!(strict.core().paint.keep.or_init().on, "{label}: PaintKeep must stay active across resize");
            assert!(copy.core().paint.keep.or_init().on, "{label}: copy PaintKeep must stay active across resize");
            #[cfg(debug_assertions)]
            {
                assert_eq!(strict.core().paint.keep.or_init().check_mismatches, 0, "{label}: check mismatch");
                assert_eq!(strict.core().paint.keep.or_init().verify_mismatches, 0, "{label}: verify mismatch");
            }
            assert_full_parity(&copy, &fresh, &label);
            if step != 2 {
                assert!(copy.core().paint.keep.or_init().last_kept > 0, "{label}: interior/offscreen subtrees must reuse PaintKeep");
            }
        }

        // Scroll into previously offscreen rows that were fast-skipped during resize and verify parity.
        for rt in [&mut strict, &mut copy, &mut fresh] {
            rt.wheel(150.0, 180.0, -360.0);
        }
        strict.frame(dt);
        copy.frame(dt);
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        fresh.frame(dt);
        #[cfg(debug_assertions)]
        {
            assert_eq!(strict.core().paint.keep.or_init().check_mismatches, 0, "scale={scale} post-resize scroll check mismatch");
            assert_eq!(strict.core().paint.keep.or_init().verify_mismatches, 0, "scale={scale} post-resize scroll verify mismatch");
        }
        assert_full_parity(&copy, &fresh, &format!("scale={scale} post-resize scroll"));
    }
}
#[test]
fn fractional_scale_1_8x_shifted_copy_preserves_bit_exact_drawn_width_on_resize() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let chip = el().key("chip").absolute(40.0, 12.0).size(26.0, 20.0).fill(Color { r: 0.25, g: 0.55, b: 0.95, a: 1.0 });
        let strip = el().key("strip").size(400.0, 60.0).child(chip);
        col().key("root").w_full().h_full().child(col().key("hscroll").w_full().h(60.0).scroll_x().child(strip))
    }
    let dt = 1.0 / 60.0;
    let make = || { let mut rt = Runtime::new((), view, (200.0, 120.0), Env::new(true, 1.8)); rt.set_wheel_glide(false); rt };
    let (mut strict, mut copy, mut fresh) = (make(), make(), make());
    #[cfg(debug_assertions)]
    strict.set_paint_keep_strict(true);
    copy.core_mut().paint.keep.or_insert().force_copy = true;
    for rt in [&mut strict, &mut copy, &mut fresh] { rt.frame(0.0); }

    // Scroll horizontally by -10 pt while widening viewport on the same frame at 1.8x:
    // `(40, w=26) -> (30, w=26)` must fail closed to fresh paint so `drawn` width stays bit-exact.
    for rt in [&mut strict, &mut copy, &mut fresh] {
        rt.wheel_xy(100.0, 30.0, -10.0, 0.0);
        rt.set_viewport((220.0, 120.0), 1.8);
    }
    strict.frame(dt);
    copy.frame(dt);
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    fresh.frame(dt);
    assert!(strict.core().paint.keep.or_init().on);
    #[cfg(debug_assertions)]
    {
        assert_eq!(strict.core().paint.keep.or_init().check_mismatches, 0, "1.8x resize shift check mismatch");
        assert_eq!(strict.core().paint.keep.or_init().verify_mismatches, 0, "1.8x resize shift verify mismatch");
    }
    assert_paint_matches(&copy, &fresh, "1.8x horizontal shift across viewport resize");
}

#[test] #[ignore = "PoseOnly subsystem removed in EG1-PR8a-1; follow-up cleanup in PR 8a-2"]
fn retained_dot_cycle_in_overscan_wakes_on_viewport_widen() {
    use crate::present::{PopulatedRange, RetainedLayerId, RetainedLayerSpec, ScrollConfig};
    use crate::{Cycle, DotCycle, DotCycleDot, ScrollSpec};

    const STOPS: &[(f32, f32)] = &[(0.0, 1.0), (0.5, 0.2), (1.0, 1.0)];
    static DOTS: [DotCycleDot; 2] = [
        DotCycleDot { x: 2.0, y: 2.0, size: 4.0, radius: 0.5, still: 0.5, cycle: Some(Cycle { period: 1.0, phase: 0.0, stops: STOPS, still: 0.5, fps: 30.0 }) },
        DotCycleDot { x: 10.0, y: 2.0, size: 4.0, radius: 0.5, still: 0.5, cycle: Some(Cycle { period: 1.0, phase: 0.5, stops: STOPS, still: 0.5, fps: 30.0 }) },
    ];
    const BG: Color = Color { r: 0.08, g: 0.09, b: 0.12, a: 1.0 };

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(72))
            .with_scroll(ScrollConfig::vertical(PopulatedRange::vertical(0.0, 600.0), 0.0));
        let dot_row = row().key("dot-row").size(200.0, 28.0).fill(BG).child(
            el().key("dot-spinner").size(16.0, 16.0).pixel_snap(false)
                .dot_cycle(DotCycle { view: 16.0, color: Color::WHITE, fps: 30.0, dots: &DOTS, essential: true }),
        );
        let list = col().key("dot-list").w_full()
            .child(el().key("top-spacer").size(200.0, 180.0).fill(BG))
            .child(dot_row)
            .child(el().key("bot-spacer").size(200.0, 220.0).fill(BG));
        el().w_full().h_full().fill(BG).child(
            col().key("dot-scroller").absolute(0.0, 0.0).size(240.0, 260.0).fill(BG)
                .scroll(ScrollSpec { stick_bottom: false }).child(list).retained_layer(spec),
        )
    }

    let make = || { let mut rt = Runtime::new((), view, (260.0, 140.0), Env::new(true, 1.0)); rt.set_system_reduced_motion(false); rt };
    let (mut copy, mut fresh) = (make(), make());
    copy.core_mut().paint.keep.or_insert().force_copy = true;
    copy.frame(0.0);
    fresh.frame(0.0);
    assert_eq!(copy.core().paint.keep.or_init().cycles.dot_cycle_count, 0, "overscan dot-cycle below window vp starts asleep");

    // Growing window height reveals `dot-row` (at y=180..208) inside the fixed 260 pt retained scrollport:
    // retained copy must reject `dot-row` so it repaints fresh and arms its wake.
    for rt in [&mut copy, &mut fresh] { rt.set_viewport((260.0, 300.0), 1.0); }
    copy.frame(1.0 / 30.0);
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    fresh.frame(1.0 / 30.0);
    assert!(copy.core().paint.keep.or_init().on);
    assert_eq!(copy.core().paint.keep.or_init().cycles.dot_cycle_count, fresh.core().paint.keep.or_init().cycles.dot_cycle_count);
    assert!(copy.core().paint.keep.or_init().cycles.dot_cycle_count > 0, "revealed retained dot-cycle must wake on viewport resize");
    assert_paint_matches(&copy, &fresh, "retained dot-cycle wake on viewport resize");
}
