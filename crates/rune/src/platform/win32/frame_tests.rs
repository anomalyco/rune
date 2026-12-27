use rune_win32::Win32::Foundation::{POINT, RECT, WPARAM};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    HTCAPTION, HTCLIENT, HTCLOSE, HTMAXBUTTON, HTMINBUTTON, HTTOP, HTTOPLEFT, HTTOPRIGHT,
    WM_ERASEBKGND, WM_GETOBJECT, WM_NCACTIVATE, WM_NCCALCSIZE, WM_NCHITTEST,
};

use crate::titlebar::{Caption, CaptionButton, CaptionState};

use crate::runtime::{DragHit, DragHitKind};

use super::{
    CaptionDoubleClickGuard, DragHitSync, HitWindow, UnframedAction, adjust_track_height,
    client_hit, custom_borders, dpi_scaled_outer_size, drag_hit_code, frame_thickness, nccalcsize_restored,
    outer_size, owned_button, suppress_caption_double_click, top_resize_thickness, unframed_action,
};

fn caption() -> Caption {
    Caption { height: 36.0, state: CaptionState::Idle, maximized: false, minimizable: true, maximizable: true, hidden: false, mirrored: false, layout: None, edges: crate::titlebar::linux::Sides::NONE, system_bar: false, csd_radius: 0.0, focused: true }
}

/// An 800 px wide restored window at 96 dpi with an 8 px top resize edge, the point in client pixels.
fn at(caption: Caption, x: i32, y: i32) -> HitWindow {
    HitWindow { caption, width: 800, dpi: 96, edge: 8, zoomed: false, resizable: true, point: POINT { x, y } }
}

fn owned(w: &HitWindow, hit: u32) -> Option<CaptionButton> { owned_button(w, hit as WPARAM) }

#[test]
fn a_system_caption_button_above_the_client_area_is_not_rune_s() {
    // A native caption band above the client area: the default procedure reports its own
    // buttons there. The press is the system's, not a press on Rune's drawn Close that the
    // release over no drawn button then cancels.
    for hit in [HTMINBUTTON, HTMAXBUTTON, HTCLOSE] {
        assert_eq!(owned(&at(caption(), 780, -12), hit), None, "hit {hit} above the client area");
    }
    assert_eq!(owned(&at(caption(), 200, 18), HTCLOSE), None, "over the app's titlebar, clear of the buttons");
    assert_eq!(owned(&at(caption(), 740, 18), HTCLOSE), None, "over Maximize");
    assert_eq!(owned(&at(caption(), 790, 2), HTCLOSE), None, "in the top resize edge");
    let fixed = Caption { maximizable: false, ..caption() };
    assert_eq!(owned(&at(fixed, 740, 18), HTMAXBUTTON), None, "a dimmed Maximize");
}

#[test]
fn a_press_on_a_drawn_caption_button_is_rune_s() {
    // 46 px buttons at 96 dpi: Minimize [662, 708), Maximize [708, 754), Close [754, 800).
    assert_eq!(owned(&at(caption(), 775, 18), HTCLOSE), Some(CaptionButton::Close));
    assert_eq!(owned(&at(caption(), 730, 18), HTMAXBUTTON), Some(CaptionButton::Maximize));
    assert_eq!(owned(&at(caption(), 685, 18), HTMINBUTTON), Some(CaptionButton::Minimize));
    assert_eq!(owned(&at(caption(), 775, 18), HTCAPTION), None);
    let zoomed = HitWindow { zoomed: true, ..at(caption(), 799, 0) };
    assert_eq!(owned(&zoomed, HTCLOSE), Some(CaptionButton::Close), "maximized: no top resize edge");
    let scaled = HitWindow { width: 1200, dpi: 144, edge: 12, ..at(caption(), 1160, 24) };
    assert_eq!(owned(&scaled, HTCLOSE), Some(CaptionButton::Close), "150%: Close is [1131, 1200)");
    let rtl = Caption { mirrored: true, ..caption() };
    assert_eq!(owned(&at(rtl, 20, 18), HTCLOSE), Some(CaptionButton::Close), "mirrored: Close is leftmost");
    assert_eq!(owned(&at(rtl, 775, 18), HTCLOSE), None);
}

#[test]
fn the_client_hit_test_finds_the_top_edge_and_the_buttons() {
    assert_eq!(client_hit(&at(caption(), 4, 2), &[]), HTTOPLEFT);
    assert_eq!(client_hit(&at(caption(), 400, 2), &[]), HTTOP);
    assert_eq!(client_hit(&at(caption(), 796, 2), &[]), HTTOPRIGHT);
    assert_eq!(client_hit(&at(caption(), 775, 18), &[]), HTCLOSE);
    assert_eq!(client_hit(&at(caption(), 400, 18), &[]), HTCLIENT);
    let fixed = HitWindow { resizable: false, ..at(caption(), 775, 2) };
    assert_eq!(client_hit(&fixed, &[]), HTCLOSE, "no top resize edge on a window that doesn't resize");
}

#[test]
fn top_resize_thickness_omits_padded_border_so_compact_titlebar_controls_stay_clickable() {
    for dpi in [96u32, 120, 144, 192] {
        let top = top_resize_thickness(dpi);
        let full = frame_thickness(dpi);
        assert!(top >= 1, "dpi {dpi}: top resize band must remain at least 1 px");
        assert!(top <= full, "dpi {dpi}: top resize band ({top}) must not exceed full frame thickness ({full})");
    }
    let edge = top_resize_thickness(96);
    assert_eq!(edge, 4, "96 DPI SM_CYFRAME is 4 px");
    let hits = [
        DragHit { rect: [20.0, 4.0, 100.0, 32.0], drag: false, double_click: false },
        DragHit { rect: [0.0, 0.0, 800.0, 36.0], drag: true, double_click: true },
    ];
    let with_edge = |x, y| HitWindow { edge, ..at(caption(), x, y) };
    assert_eq!(client_hit(&with_edge(400, edge - 1), &hits), HTTOP);
    assert_eq!(client_hit(&with_edge(50, edge), &hits), HTCLIENT, "button top clears SM_CYFRAME");
    assert_eq!(client_hit(&with_edge(400, edge), &hits), HTCAPTION, "bare titlebar clears SM_CYFRAME");
    assert_eq!(client_hit(&with_edge(775, edge), &hits), HTCLOSE, "close button clears SM_CYFRAME");
}

fn standard_96() -> RECT {
    RECT { left: 8, top: 31, right: 8, bottom: 8 }
}

fn standard_144() -> RECT {
    RECT { left: 11, top: 45, right: 11, bottom: 11 }
}

#[test]
fn restored_custom_frame_leaves_zero_top_inset() {
    for standard in [standard_96(), standard_144()] {
        let b = custom_borders(standard);
        assert_eq!((b.left, b.top, b.right, b.bottom), (standard.left, 0, standard.right, standard.bottom));

        let outer = RECT { left: 100, top: 50, right: 916, bottom: 658 };
        let def_client = RECT {
            left: outer.left + standard.left,
            top: outer.top + standard.top,
            right: outer.right - standard.right,
            bottom: outer.bottom - standard.bottom,
        };
        let client = nccalcsize_restored(outer, def_client);
        assert_eq!(client.top, outer.top, "WM_NCCALCSIZE must leave a 0 top inset on restored windows");
        assert_eq!((client.left, client.right, client.bottom), (def_client.left, def_client.right, def_client.bottom));
    }
}

#[test]
fn restored_border_math_is_consistent_across_size_placement_and_dpi() {
    let std_96 = standard_96();
    let std_144 = standard_144();

    // request_inner_size -> WM_NCCALCSIZE -> restored_borders (placement) round-trip at 96 dpi.
    let (ow, oh) = outer_size(800, 600, std_96);
    assert_eq!((ow, oh), (816, 608));
    let outer = RECT { left: 120, top: 80, right: 120 + ow, bottom: 80 + oh };
    let def_client = RECT {
        left: outer.left + std_96.left,
        top: outer.top + std_96.top,
        right: outer.right - std_96.right,
        bottom: outer.bottom - std_96.bottom,
    };
    let client = nccalcsize_restored(outer, def_client);
    assert_eq!((client.right - client.left, client.bottom - client.top), (800, 600));
    let b = custom_borders(std_96);
    assert_eq!((ow - b.left - b.right, oh - b.top - b.bottom), (800, 600));

    // WM_GETMINMAXINFO removes the entire standard top border from winit's min/max track heights.
    assert_eq!(adjust_track_height(0, 200 + std_96.top + std_96.bottom, std_96), outer_size(800, 200, std_96).1);
    assert_eq!(adjust_track_height(0, 900 + std_144.top + std_144.bottom, std_144), outer_size(1200, 900, std_144).1);
    assert_eq!(adjust_track_height(300, 300, std_96), 300, "untouched track height stays unchanged");
    assert_eq!(adjust_track_height(0, 10, std_96), 1, "adjusted track height clamps at 1");

    // WM_GETDPISCALEDSIZE scales client size and adds only sides + bottom (0 top inset).
    let scaled_up = dpi_scaled_outer_size(800, 600, 96, 144, std_144);
    assert_eq!((scaled_up.cx, scaled_up.cy), (1222, 911));
    let scaled_down = dpi_scaled_outer_size(1200, 900, 144, 96, std_96);
    assert_eq!((scaled_down.cx, scaled_down.cy), (816, 608));
    let zero_old = dpi_scaled_outer_size(100, 100, 0, 96, std_96);
    assert_eq!((zero_old.cx, zero_old.cy), (9600 + 16, 9600 + 8));
}

#[test]
fn window_drag_regions_answer_htcaption_after_edges_caption_buttons_and_interactive_children() {
    // Full-width titlebar [0, 0, 800, 36] with a button [20, 4, 100, 32] painted above it.
    let hits = [
        DragHit { rect: [20.0, 4.0, 100.0, 32.0], drag: false, double_click: false },
        DragHit { rect: [0.0, 0.0, 800.0, 36.0], drag: true, double_click: true },
    ];
    // Bare titlebar returns HTCAPTION.
    assert_eq!(client_hit(&at(caption(), 400, 18), &hits), HTCAPTION);
    // Interactive child inside .window_drag() returns HTCLIENT.
    assert_eq!(client_hit(&at(caption(), 50, 18), &hits), HTCLIENT);
    // Body below titlebar returns HTCLIENT.
    assert_eq!(client_hit(&at(caption(), 400, 100), &hits), HTCLIENT);
    // Top resize edge still wins over .window_drag() when restored and resizable.
    assert_eq!(client_hit(&at(caption(), 4, 2), &hits), HTTOPLEFT);
    assert_eq!(client_hit(&at(caption(), 400, 2), &hits), HTTOP);
    assert_eq!(client_hit(&at(caption(), 796, 2), &hits), HTTOPRIGHT);
    // Maximized window has no top resize edge, so y=2 in the bare band returns HTCAPTION.
    let zoomed = HitWindow { zoomed: true, ..at(caption(), 400, 2) };
    assert_eq!(client_hit(&zoomed, &hits), HTCAPTION);
    // Caption buttons still win over full-width .window_drag(), keeping mouse/Snap Layouts intact.
    assert_eq!(client_hit(&at(caption(), 685, 18), &hits), HTMINBUTTON);
    assert_eq!(client_hit(&at(caption(), 730, 18), &hits), HTMAXBUTTON);
    assert_eq!(client_hit(&at(caption(), 775, 18), &hits), HTCLOSE);
    // A dimmed Maximize button stays HTCLIENT rather than turning into HTCAPTION.
    let no_max = Caption { maximizable: false, ..caption() };
    assert_eq!(client_hit(&at(no_max, 730, 18), &hits), HTCLIENT);
    // 150% DPI scaling (144 dpi): 400 pt -> 600 px, 18 pt -> 27 px.
    let scaled_bare = HitWindow { width: 1200, dpi: 144, edge: 12, ..at(caption(), 600, 27) };
    assert_eq!(client_hit(&scaled_bare, &hits), HTCAPTION);
    let scaled_btn = HitWindow { width: 1200, dpi: 144, edge: 12, ..at(caption(), 75, 27) };
    assert_eq!(client_hit(&scaled_btn, &hits), HTCLIENT);
    // Borderless drag subclass helper uses the same bare-drag hit test.
    assert_eq!(drag_hit_code(96, POINT { x: 400, y: 18 }, &hits), HTCAPTION);
    assert_eq!(drag_hit_code(96, POINT { x: 50, y: 18 }, &hits), HTCLIENT);
    assert_eq!(drag_hit_code(96, POINT { x: 400, y: 100 }, &hits), HTCLIENT);
}

#[test]
fn runtime_window_drag_hits_respect_children_modals_tooltips_and_zoom() {
    use crate::{Cx, El, Env, Runtime, TextEdit, TextStyle, col, el, row, text, text_input};

    #[derive(Default)]
    struct S {
        modal: bool,
        zoom: f32,
        note: TextEdit,
    }

    fn view(s: &S, cx: &mut Cx<S>) -> El {
        if s.zoom > 0.0 { cx.zoom(s.zoom); }
        let bar = row().key("bar").size(800.0, 36.0).window_drag()
            .child(el().key("btn").size(60.0, 36.0).on_press(|_: &mut S| {}))
            .child(el().key("nodrag").size(60.0, 36.0).no_window_drag())
            .child(el().key("badge").size(40.0, 36.0).help("Status"))
            .child(text_input(&s.note, TextStyle::new(14.0, 400.0)).key("input").label("Search").size(100.0, 28.0).on_edit(|s: &mut S| &mut s.note))
            .child(text("Title"));
        let modal = s.modal.then(|| el().key("sheet").size(200.0, 100.0).modal(true, |s: &mut S| s.modal = false));
        col().size(800.0, 400.0).child(bar).children(modal)
    }

    let mut rt = Runtime::new(S { modal: false, zoom: 1.0, note: TextEdit::new("") }, view, (800.0, 400.0), Env::default());
    rt.frame(0.0);

    let hits = rt.core().window_drag_hits();
    // Interactive button [0..60], .no_window_drag() [60..120], tooltip badge [120..160],
    // text input [160..260] all stay HTCLIENT.
    assert_eq!(client_hit(&at(caption(), 30, 18), &hits), HTCLIENT, "button inside .window_drag()");
    assert_eq!(client_hit(&at(caption(), 90, 18), &hits), HTCLIENT, ".no_window_drag() child");
    assert_eq!(client_hit(&at(caption(), 140, 18), &hits), HTCLIENT, "tooltip-only badge");
    assert_eq!(client_hit(&at(caption(), 210, 18), &hits), HTCLIENT, "text input inside .window_drag()");
    // Non-selectable plain text and bare band [260..662] return HTCAPTION.
    assert_eq!(client_hit(&at(caption(), 280, 18), &hits), HTCAPTION, "plain title text inside .window_drag()");
    assert_eq!(client_hit(&at(caption(), 450, 18), &hits), HTCAPTION, "bare drag region");
    // Caption buttons and top resize edge stay intact.
    assert_eq!(client_hit(&at(caption(), 450, 2), &hits), HTTOP);
    assert_eq!(client_hit(&at(caption(), 775, 18), &hits), HTCLOSE);

    // Active modal empties drag hits so titlebar clicks reach Rune to dismiss the modal,
    // while top resize edge and caption buttons still work.
    rt.update(|s, _| s.modal = true);
    rt.frame(1.0 / 60.0);
    let modal_hits = rt.core().window_drag_hits();
    assert!(modal_hits.is_empty(), "active modal must clear HTCAPTION regions");
    assert_eq!(client_hit(&at(caption(), 450, 18), &modal_hits), HTCLIENT);
    assert_eq!(client_hit(&at(caption(), 450, 2), &modal_hits), HTTOP);
    assert_eq!(client_hit(&at(caption(), 775, 18), &modal_hits), HTCLOSE);

    // Zoom 1.25 scales view rects into window points: button [0..60] becomes [0..75] window pt,
    // titlebar height 36 becomes 45 window pt.
    rt.update(|s, _| { s.modal = false; s.zoom = 1.25; });
    rt.frame(1.0 / 60.0);
    let zoomed_hits = rt.core().window_drag_hits();
    assert_eq!(drag_hit_code(96, POINT { x: 70, y: 20 }, &zoomed_hits), HTCLIENT, "zoomed button covers x=70");
    assert_eq!(drag_hit_code(96, POINT { x: 450, y: 40 }, &zoomed_hits), HTCAPTION, "zoomed 36 pt bar reaches y=40");
    assert_eq!(drag_hit_code(96, POINT { x: 450, y: 50 }, &zoomed_hits), HTCLIENT, "below zoomed 45 pt bar");
}

#[test]
fn window_resize_strip_above_window_drag_stays_htclient_so_press_reaches_rune() {
    use crate::{Cx, El, Env, Runtime, col, el};
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(400.0, 200.0)
            .child(el().key("bar").size(400.0, 40.0).window_drag())
            .child(el().key("resize-n").pin(Some(0.0), Some(0.0), Some(0.0), None).h(6.0).window_resize(crate::ResizeEdge::North))
    }
    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::default());
    rt.frame(0.0);
    let hits = rt.core().window_drag_hits();
    assert_eq!(drag_hit_code(96, POINT { x: 200, y: 3 }, &hits), HTCLIENT, "resize strip wins over .window_drag()");
    assert_eq!(drag_hit_code(96, POINT { x: 200, y: 20 }, &hits), HTCAPTION, "uncovered titlebar still drags");
}

#[test]
fn drag_hit_sync_skips_idle_and_unrelated_motion_and_updates_on_drag_changes() {
    let mut sync = DragHitSync::default();
    let vp = (800.0, 600.0);
    assert!(sync.needs_update(1, 1, 1.0, 1.0, vp, false), "initial frame syncs");
    assert!(!sync.needs_update(1, 1, 1.0, 1.0, vp, false), "unchanged frame does zero work");
    assert!(sync.needs_update(2, 1, 1.0, 1.0, vp, false), "layout commit updates");
    assert!(!sync.needs_update(2, 1, 1.0, 1.0, vp, false));
    assert!(sync.needs_update(2, 2, 1.0, 1.0, vp, false), "drag_hit_gen bump updates without commit");
    assert!(!sync.needs_update(2, 2, 1.0, 1.0, vp, false), "steady drag_hit_gen skips even while animating");
    assert!(sync.needs_update(2, 2, 1.25, 1.0, vp, false), "zoom change updates");
    assert!(sync.needs_update(2, 2, 1.25, 1.5, vp, false), "DPI scale change updates");
    assert!(sync.needs_update(2, 2, 1.25, 1.5, (1024.0, 600.0), false), "viewport resize updates");
    assert!(sync.needs_update(2, 2, 1.25, 1.5, (1024.0, 600.0), true), "fullscreen/modal suppression updates");
    assert!(!sync.needs_update(2, 2, 1.25, 1.5, (1024.0, 600.0), true));
    assert!(sync.needs_update(2, 2, 1.25, 1.5, (1024.0, 600.0), false), "leaving fullscreen/modal updates");
    assert!(!sync.needs_update(2, 2, 1.25, 1.5, (1024.0, 600.0), false));
}

#[test]
fn runtime_drag_hit_sync_skips_non_titlebar_animation_and_tracks_titlebar_resize() {
    use crate::{Color, Cx, El, Env, Live, Runtime, col, el, row};

    struct S {
        spinner_opacity: Live<f32>,
        spinner_fill: Live<Color>,
        bar_offset: Live<[f32; 2]>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let bar = row()
            .key("bar")
            .size(600.0, 36.0)
            .live_offset(&s.bar_offset)
            .window_drag()
            .child(el().key("btn").size(60.0, 36.0).on_press(|_: &mut S| {}));
        let spinner = el()
            .key("spinner")
            .size(20.0, 20.0)
            .live_opacity(&s.spinner_opacity)
            .live_fill(&s.spinner_fill);
        col().size(800.0, 400.0).child(bar).child(spinner)
    }

    let state = S {
        spinner_opacity: Live::new(0.4),
        spinner_fill: Live::new(Color::WHITE),
        bar_offset: Live::new([0.0, 0.0]),
    };
    let mut rt = Runtime::new(state, view, (800.0, 400.0), Env::default());
    let mut sync = DragHitSync::default();
    let check = |sync: &mut DragHitSync, rt: &Runtime<S>| {
        let c = rt.core();
        sync.needs_update(c.commit_generation(), c.tree.drag_hit_gen, c.zoom(), c.env.scale, c.viewport, c.has_window_modal())
    };

    rt.frame(0.0);
    assert!(check(&mut sync, &rt), "first frame syncs drag hits");

    // Non-titlebar opacity (> 0.001) and color animation repaints without bumping drag_hit_gen.
    rt.state.spinner_opacity.set(0.85);
    rt.state.spinner_fill.set(Color::BLACK);
    rt.frame(1.0 / 60.0);
    assert!(!check(&mut sync, &rt), "spinner repaint must skip DragHitSync update");

    // Moving the titlebar drag region via live offset updates drag hits immediately.
    rt.state.bar_offset.set([120.0, 0.0]);
    rt.frame(1.0 / 60.0);
    assert!(check(&mut sync, &rt), "titlebar motion must trigger DragHitSync update immediately");
    let hits = rt.core().window_drag_hits();
    assert_eq!(drag_hit_code(96, POINT { x: 40, y: 18 }, &hits), HTCLIENT, "shifted bar vacated x=40");
    assert_eq!(drag_hit_code(96, POINT { x: 250, y: 18 }, &hits), HTCAPTION, "shifted bar drags at x=250");
}

#[test]
fn hidden_caption_keeps_top_resize_edge_and_releases_button_area_to_client_or_drag() {
    let hidden = Caption { hidden: true, ..caption() };
    // Top resize edges and corners stay active when controls are hidden.
    assert_eq!(client_hit(&at(hidden, 4, 2), &[]), HTTOPLEFT, "top-left resize corner");
    assert_eq!(client_hit(&at(hidden, 400, 2), &[]), HTTOP, "top resize edge");
    assert_eq!(client_hit(&at(hidden, 796, 2), &[]), HTTOPRIGHT, "top-right resize corner");

    // Without drag hits, the entire caption button strip answers HTCLIENT and owns no button.
    for (x, hit) in [(685, HTMINBUTTON), (730, HTMAXBUTTON), (775, HTCLOSE)] {
        assert_eq!(client_hit(&at(hidden, x, 18), &[]), HTCLIENT, "hidden button at x={x}");
        assert_eq!(owned(&at(hidden, x, 18), hit), None, "hidden caption owns no button at x={x}");
    }

    // Mirrored (RTL) and 150% DPI also release the button strip to HTCLIENT.
    let hidden_rtl = Caption { hidden: true, mirrored: true, ..caption() };
    for (x, hit) in [(20, HTCLOSE), (70, HTMAXBUTTON), (115, HTMINBUTTON)] {
        assert_eq!(client_hit(&at(hidden_rtl, x, 18), &[]), HTCLIENT, "hidden RTL button at x={x}");
        assert_eq!(owned(&at(hidden_rtl, x, 18), hit), None, "hidden RTL caption owns no button at x={x}");
    }
    let scaled = HitWindow { width: 1200, dpi: 144, edge: 12, ..at(hidden, 1160, 24) };
    assert_eq!(client_hit(&scaled, &[]), HTCLIENT, "150% DPI hidden Close area");
    assert_eq!(owned(&scaled, HTCLOSE), None, "150% DPI hidden Close owned_button");

    // With a full-width .window_drag() bar and an app-drawn Close button [754..800],
    // top edge still resizes, the app button stays HTCLIENT, and bare space answers HTCAPTION.
    let hits = [
        DragHit { rect: [754.0, 0.0, 800.0, 36.0], drag: false, double_click: false },
        DragHit { rect: [0.0, 0.0, 800.0, 36.0], drag: true, double_click: true },
    ];
    assert_eq!(client_hit(&at(hidden, 796, 2), &hits), HTTOPRIGHT, "top-right resize beats drag");
    assert_eq!(client_hit(&at(hidden, 775, 18), &hits), HTCLIENT, "app-drawn close button stays HTCLIENT");
    assert_eq!(client_hit(&at(hidden, 685, 18), &hits), HTCAPTION, "bare titlebar over hidden min slot drags");
    let zoomed = HitWindow { zoomed: true, ..at(hidden, 775, 2) };
    assert_eq!(client_hit(&zoomed, &hits), HTCLIENT, "maximized app-drawn close button at y=2");
    assert_eq!(owned(&zoomed, HTCLOSE), None, "maximized hidden caption owns no Close button");
}

#[test]
fn unframed_fullscreen_subclass_still_suppresses_erase_and_ncactivate_while_forwarding_geometry() {
    assert_eq!(unframed_action(WM_ERASEBKGND), UnframedAction::EraseHandled);
    assert_eq!(unframed_action(WM_NCACTIVATE), UnframedAction::SuppressNcActivate);
    assert_eq!(unframed_action(WM_NCCALCSIZE), UnframedAction::Forward);
    assert_eq!(unframed_action(WM_NCHITTEST), UnframedAction::Forward);
    assert_eq!(unframed_action(WM_GETOBJECT), UnframedAction::Forward);
}

#[test]
fn standard_frame_borders_include_menu_bar_height_when_attached() {
    use rune_win32::Win32::UI::WindowsAndMessaging::{WS_EX_APPWINDOW, WS_OVERLAPPEDWINDOW};

    for dpi in [96u32, 144u32] {
        let without = super::borders_for_styles(WS_OVERLAPPEDWINDOW, WS_EX_APPWINDOW, false, dpi);
        let with_menu = super::borders_for_styles(WS_OVERLAPPEDWINDOW, WS_EX_APPWINDOW, true, dpi);
        assert_eq!(with_menu.left, without.left, "dpi {dpi}: left border unchanged");
        assert_eq!(with_menu.right, without.right, "dpi {dpi}: right border unchanged");
        assert_eq!(with_menu.bottom, without.bottom, "dpi {dpi}: bottom border unchanged");
        assert!(
            with_menu.top > without.top,
            "dpi {dpi}: bMenu = TRUE must add menu bar height to top border (without={}, with={})",
            without.top,
            with_menu.top,
        );
    }
}

#[test]
fn window_drag_only_answers_htcaption_and_suppresses_caption_double_click() {
    use crate::{Cx, El, Env, Runtime, el, row};

    // 1. Direct hit table: both Drag and DragOnly answer HTCAPTION, while only DragOnly sets
    //    suppress_caption_double_click (at 96 DPI and 144 DPI / 150% scale).
    let hits = [
        DragHit { rect: [20.0, 4.0, 80.0, 32.0], drag: false, double_click: false },
        DragHit { rect: [0.0, 0.0, 300.0, 36.0], drag: true, double_click: false },
        DragHit { rect: [300.0, 0.0, 800.0, 36.0], drag: true, double_click: true },
    ];
    assert_eq!(client_hit(&at(caption(), 150, 18), &hits), HTCAPTION, "drag_only answers HTCAPTION");
    assert_eq!(client_hit(&at(caption(), 450, 18), &hits), HTCAPTION, "window_drag answers HTCAPTION");
    assert_eq!(client_hit(&at(caption(), 50, 18), &hits), HTCLIENT, "interactive child answers HTCLIENT");
    assert_eq!(client_hit(&at(caption(), 150, 2), &hits), HTTOP, "top resize edge still beats drag_only");
    assert_eq!(drag_hit_code(96, POINT { x: 150, y: 18 }, &hits), HTCAPTION);
    assert_eq!(drag_hit_code(144, POINT { x: 225, y: 27 }, &hits), HTCAPTION);

    assert!(suppress_caption_double_click(96, POINT { x: 150, y: 18 }, &hits), "96 DPI drag_only suppresses WM_NCLBUTTONDBLCLK");
    assert!(suppress_caption_double_click(144, POINT { x: 225, y: 27 }, &hits), "144 DPI drag_only suppresses WM_NCLBUTTONDBLCLK");
    assert!(!suppress_caption_double_click(96, POINT { x: 450, y: 18 }, &hits), "window_drag keeps native WM_NCLBUTTONDBLCLK");
    assert!(!suppress_caption_double_click(144, POINT { x: 675, y: 27 }, &hits), "144 DPI window_drag keeps native WM_NCLBUTTONDBLCLK");
    assert!(!suppress_caption_double_click(96, POINT { x: 50, y: 18 }, &hits), "child control is Client, not suppressed");
    assert!(!suppress_caption_double_click(96, POINT { x: 150, y: 80 }, &hits), "below bar is Client");
    assert!(!suppress_caption_double_click(0, POINT { x: 150, y: 18 }, &hits), "dpi=0 returns false");

    // 2. Runtime commit + DragHitSync: switching a bar between window_drag() and window_drag_only()
    //    refreshes drag hits and flips the WM_NCLBUTTONDBLCLK predicate cleanly.
    struct S { drag_only: bool }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let left = row().key("left").size(300.0, 36.0)
            .child(el().key("btn").size(60.0, 36.0).on_press(|_: &mut S| {}))
            .child(el().key("nodrag").size(60.0, 36.0).no_window_drag());
        let left = if s.drag_only { left.window_drag_only() } else { left.window_drag() };
        row().key("bar").size(600.0, 36.0)
            .child(left)
            .child(el().key("right").size(300.0, 36.0).window_drag())
    }

    let mut rt = Runtime::new(S { drag_only: true }, view, (600.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut sync = DragHitSync::default();
    let needs = |sync: &mut DragHitSync, rt: &Runtime<S>| {
        sync.needs_update(rt.core().commit_generation(), rt.core().drag_hit_gen(), rt.core().zoom(), rt.core().env.scale, rt.core().viewport, false)
    };
    assert!(needs(&mut sync, &rt));
    let hits = rt.core().window_drag_hits();
    assert_eq!(crate::runtime::drag_hit_at(&hits, 200.0, 18.0), DragHitKind::Caption { double_click: false });
    assert_eq!(crate::runtime::drag_hit_at(&hits, 450.0, 18.0), DragHitKind::Caption { double_click: true });
    assert_eq!(crate::runtime::drag_hit_at(&hits, 30.0, 18.0), DragHitKind::Client);
    assert_eq!(crate::runtime::drag_hit_at(&hits, 90.0, 18.0), DragHitKind::Client);
    assert_eq!(drag_hit_code(96, POINT { x: 200, y: 18 }, &hits), HTCAPTION);
    assert!(suppress_caption_double_click(96, POINT { x: 200, y: 18 }, &hits));
    assert!(!suppress_caption_double_click(96, POINT { x: 450, y: 18 }, &hits));

    // Toggle back to window_drag() -> DragHitSync marks dirty and suppression turns off.
    rt.update(|s, _| s.drag_only = false);
    rt.frame(0.016);
    assert!(needs(&mut sync, &rt), "switching window_drag_only -> window_drag must trigger DragHitSync");
    let hits2 = rt.core().window_drag_hits();
    assert_eq!(crate::runtime::drag_hit_at(&hits2, 200.0, 18.0), DragHitKind::Caption { double_click: true });
    assert!(!suppress_caption_double_click(96, POINT { x: 200, y: 18 }, &hits2));
}

#[test]
fn window_drag_thresholded_stays_htclient_and_syncs_with_drag_hit_sync() {
    use crate::{Cx, El, Env, Runtime, el, row};

    #[derive(Clone, Copy)]
    enum Mode { Thresholded, Drag, DragOnly }
    struct S { mode: Mode }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let left = row().key("left").size(300.0, 36.0)
            .child(el().key("btn").size(60.0, 36.0).on_press(|_: &mut S| {}));
        let left = match s.mode {
            Mode::Thresholded => left.window_drag_thresholded(),
            Mode::Drag => left.window_drag(),
            Mode::DragOnly => left.window_drag_only(),
        };
        el().key("bar").size(600.0, 36.0)
            .child(
                row().key("split").size(600.0, 36.0)
                    .child(left)
                    .child(el().key("right").size(300.0, 36.0).window_drag()),
            )
            .child(el().key("overlay").absolute(350.0, 0.0).size(100.0, 36.0).window_drag_thresholded())
    }

    let mut rt = Runtime::new(S { mode: Mode::Thresholded }, view, (600.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut sync = DragHitSync::default();
    let needs = |sync: &mut DragHitSync, rt: &Runtime<S>| {
        sync.needs_update(rt.core().commit_generation(), rt.core().drag_hit_gen(), rt.core().zoom(), rt.core().env.scale, rt.core().viewport, false)
    };
    assert!(needs(&mut sync, &rt));
    let hits = rt.core().window_drag_hits();
    assert_eq!(crate::runtime::drag_hit_at(&hits, 200.0, 18.0), DragHitKind::Client);
    assert_eq!(rt.core().window_drag_hit_at(200.0, 18.0), DragHitKind::Client);
    assert_eq!(drag_hit_code(96, POINT { x: 200, y: 18 }, &hits), HTCLIENT);
    assert_eq!(client_hit(&at(caption(), 200, 18), &hits), HTCLIENT, "thresholded bar stays HTCLIENT");
    assert_eq!(client_hit(&at(caption(), 200, 2), &hits), HTTOP, "top resize edge still beats thresholded bar");
    assert_eq!(client_hit(&at(caption(), 400, 18), &hits), HTCLIENT, "thresholded overlay shadows window_drag");
    assert_eq!(rt.core().window_drag_hit_at(400.0, 18.0), DragHitKind::Client);
    assert_eq!(client_hit(&at(caption(), 520, 18), &hits), HTCAPTION, "uncovered window_drag stays HTCAPTION");

    for (t, mode, expected, code) in [
        (0.016, Mode::Drag, DragHitKind::Caption { double_click: true }, HTCAPTION),
        (0.032, Mode::Thresholded, DragHitKind::Client, HTCLIENT),
        (0.048, Mode::DragOnly, DragHitKind::Caption { double_click: false }, HTCAPTION),
        (0.064, Mode::Thresholded, DragHitKind::Client, HTCLIENT),
    ] {
        rt.update(|s, _| s.mode = mode);
        rt.frame(t);
        assert!(needs(&mut sync, &rt), "mode toggle at {t} must refresh DragHitSync");
        let h = rt.core().window_drag_hits();
        assert_eq!(crate::runtime::drag_hit_at(&h, 200.0, 18.0), expected);
        assert_eq!(rt.core().window_drag_hit_at(200.0, 18.0), expected);
        assert_eq!(drag_hit_code(96, POINT { x: 200, y: 18 }, &h), code);
    }
}

#[test]
fn caption_double_click_guard_suppresses_cross_region_drag_only_to_drag() {
    let hits = [
        DragHit { rect: [0.0, 0.0, 300.0, 36.0], drag: true, double_click: false },
        DragHit { rect: [300.0, 0.0, 800.0, 36.0], drag: true, double_click: true },
    ];
    let guard = CaptionDoubleClickGuard::new();
    let only_pt = POINT { x: 299, y: 18 };
    let drag_pt = POINT { x: 301, y: 18 };

    // 1. Cross-region DragOnly -> Drag within Windows' native slop: first press disarms zoom,
    //    so WM_NCLBUTTONDBLCLK on Drag is still suppressed.
    guard.note_nc_down(HTCAPTION as WPARAM, 96, only_pt, &hits);
    assert!(
        guard.should_suppress_dblclk(HTCAPTION as WPARAM, 96, drag_pt, &hits),
        "DragOnly -> Drag must suppress WM_NCLBUTTONDBLCLK",
    );

    // 2. Subsequent Drag -> Drag double-click works normally once guard reset.
    guard.note_nc_down(HTCAPTION as WPARAM, 96, drag_pt, &hits);
    assert!(
        !guard.should_suppress_dblclk(HTCAPTION as WPARAM, 96, drag_pt, &hits),
        "Drag -> Drag must keep native WM_NCLBUTTONDBLCLK",
    );

    // 3. Cross-region Drag -> DragOnly suppresses on the second click.
    guard.note_nc_down(HTCAPTION as WPARAM, 96, drag_pt, &hits);
    assert!(
        guard.should_suppress_dblclk(HTCAPTION as WPARAM, 96, only_pt, &hits),
        "Drag -> DragOnly must suppress WM_NCLBUTTONDBLCLK",
    );

    // 4. Client click (WM_LBUTTONDOWN) or non-caption NC click resets a prior DragOnly click.
    guard.note_nc_down(HTCAPTION as WPARAM, 96, only_pt, &hits);
    guard.note_client_down();
    assert!(
        !guard.should_suppress_dblclk(HTCAPTION as WPARAM, 96, drag_pt, &hits),
        "client click must clear prior DragOnly suppression",
    );
    guard.note_nc_down(HTCAPTION as WPARAM, 96, only_pt, &hits);
    guard.note_nc_down(HTTOP as WPARAM, 96, POINT { x: 299, y: 2 }, &hits);
    assert!(
        !guard.should_suppress_dblclk(HTCAPTION as WPARAM, 96, drag_pt, &hits),
        "non-caption NC click must clear prior DragOnly suppression",
    );

    // 5. Non-HTCAPTION WM_NCLBUTTONDBLCLK is never suppressed (and does not touch guard).
    guard.note_nc_down(HTCAPTION as WPARAM, 96, only_pt, &hits);
    assert!(!guard.should_suppress_dblclk(HTTOP as WPARAM, 96, POINT { x: 299, y: 2 }, &hits));
    assert!(guard.should_suppress_dblclk(HTCAPTION as WPARAM, 96, drag_pt, &hits));

    // 6. Scaled DPI (144 DPI / 150%) cross-region DragOnly -> Drag suppression.
    guard.note_nc_down(HTCAPTION as WPARAM, 144, POINT { x: 448, y: 27 }, &hits);
    assert!(
        guard.should_suppress_dblclk(HTCAPTION as WPARAM, 144, POINT { x: 452, y: 27 }, &hits),
        "144 DPI DragOnly -> Drag must suppress WM_NCLBUTTONDBLCLK",
    );
}

mod live_hwnd_tests {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use rune_win32::Win32::Foundation::{E_NOINTERFACE, HWND, LPARAM, LRESULT, RECT};
    use rune_win32::Win32::UI::Accessibility::UiaRootObjectId;
    use rune_win32::Win32::UI::HiDpi::GetDpiForWindow;
    use rune_win32::Win32::UI::WindowsAndMessaging::{
        DestroyWindow, GWL_STYLE, GetWindowLongPtrW, IsWindowVisible, IsZoomed,
        NCCALCSIZE_PARAMS, OBJID_CLIENT, OBJID_TITLEBAR, SendMessageW, SetWindowLongPtrW,
        WINDOWPOS, WM_GETOBJECT, WM_NCCALCSIZE, WS_CAPTION, WS_MAXIMIZE, WS_OVERLAPPEDWINDOW,
    };
    use winit::platform::windows::{
        Win32A11yHook, Win32HookOutcome, Win32Next, Win32ResizeModalHook, create_standalone_hwnd,
        set_hwnd_a11y_hook, set_hwnd_chrome_hook, set_hwnd_resize_modal_hook,
    };

    use super::super::{
        CaptionDoubleClickGuard, CustomFrameHook, FRAMED, State, borders, frame_thickness, framed,
        installed,
    };
    use crate::titlebar::CaptionState;

    #[derive(Default)]
    struct GetObjectProbe {
        a11y_handled: RefCell<Vec<LPARAM>>,
        forwarded: RefCell<Vec<LPARAM>>,
    }

    struct A11yGetObjectProbe(Rc<GetObjectProbe>);

    impl Win32A11yHook for A11yGetObjectProbe {
        fn on_message(&self, _hwnd: isize, message: u32, _wparam: usize, lparam: isize) -> Win32HookOutcome {
            if message == WM_GETOBJECT && (lparam as i32 == OBJID_CLIENT || lparam as i32 == UiaRootObjectId) {
                self.0.a11y_handled.borrow_mut().push(lparam);
                self.0.forwarded.borrow_mut().push(lparam);
                return Win32HookOutcome::Handled(0);
            }
            Win32HookOutcome::Pass
        }
    }

    struct LowerGetObjectProbe(Rc<GetObjectProbe>);

    impl Win32ResizeModalHook for LowerGetObjectProbe {
        fn around_message(
            &self,
            _hwnd: isize,
            message: u32,
            _wparam: usize,
            lparam: isize,
            next: &mut Win32Next<'_>,
        ) -> isize {
            if message == WM_GETOBJECT {
                self.0.forwarded.borrow_mut().push(lparam);
                return 0;
            }
            next.call()
        }
    }

    struct LiveCustomFrameHwnd {
        hwnd: HWND,
        _state: Rc<State>,
        probe: Rc<GetObjectProbe>,
    }

    impl LiveCustomFrameHwnd {
        fn new(style: u32) -> Self {
            let raw = create_standalone_hwnd(style, 0, [100, 60, 820, 620], false)
                .expect("create_standalone_hwnd failed");
            let hwnd = raw as HWND;
            // SAFETY: read-only visibility query on the live window just created on this thread.
            assert_eq!(unsafe { IsWindowVisible(hwnd) }, 0, "test window must remain hidden");

            let probe = Rc::new(GetObjectProbe::default());
            assert!(set_hwnd_a11y_hook(raw, Some(Rc::new(A11yGetObjectProbe(Rc::clone(&probe))))));
            assert!(set_hwnd_resize_modal_hook(raw, Some(Rc::new(LowerGetObjectProbe(Rc::clone(&probe))))));

            let state = Rc::new(State {
                height: Cell::new(36.0),
                controls: Cell::new(true),
                caption: Cell::new(CaptionState::Idle),
                dpi_rect: Cell::new(None),
                drag_hits: RefCell::new(Vec::new()),
                caption_dblclk: CaptionDoubleClickGuard::new(),
            });
            assert!(set_hwnd_chrome_hook(raw, Some(Rc::new(CustomFrameHook(Rc::clone(&state))))));
            FRAMED.with(|f| f.borrow_mut().push(hwnd as usize));
            Self { hwnd, _state: state, probe }
        }
    }

    impl Drop for LiveCustomFrameHwnd {
        fn drop(&mut self) {
            // SAFETY: destroys the test window on this thread; `WM_NCDESTROY` cleans `FRAMED`.
            unsafe {
                DestroyWindow(self.hwnd);
            }
            assert!(!installed(self.hwnd), "WM_NCDESTROY must clean FRAMED");
        }
    }

    fn rect_key(r: RECT) -> [i32; 4] {
        [r.left, r.top, r.right, r.bottom]
    }

    fn calc_client_both(hwnd: HWND, outer: RECT) -> ([i32; 4], [i32; 4]) {
        let mut rect_w0 = outer;
        let lparam_w0 = (&raw mut rect_w0).expose_provenance() as LPARAM;
        // SAFETY: `hwnd` is live on this thread and `lparam_w0` addresses `rect_w0` for `wParam == 0`.
        let ret_w0 = unsafe { SendMessageW(hwnd, WM_NCCALCSIZE, 0, lparam_w0) };
        assert_eq!(ret_w0, 0, "WM_NCCALCSIZE(wParam=0) must return 0");

        let mut pos = WINDOWPOS {
            hwnd,
            hwndInsertAfter: std::ptr::null_mut(),
            x: outer.left,
            y: outer.top,
            cx: outer.right - outer.left,
            cy: outer.bottom - outer.top,
            flags: 0,
        };
        let mut params_w1 = NCCALCSIZE_PARAMS {
            rgrc: [outer, outer, outer],
            lppos: &raw mut pos,
        };
        let lparam_w1 = (&raw mut params_w1).expose_provenance() as LPARAM;
        // SAFETY: `hwnd` is live on this thread and `lparam_w1` addresses `params_w1` for `wParam != 0`.
        let ret_w1 = unsafe { SendMessageW(hwnd, WM_NCCALCSIZE, 1, lparam_w1) };
        assert_eq!(ret_w1, 0, "WM_NCCALCSIZE(wParam=1) without dpi_drag must return 0");
        (rect_key(rect_w0), rect_key(params_w1.rgrc[0]))
    }

    #[test]
    fn wm_nccalcsize_wparam_zero_matches_wparam_one_for_restored_and_maximized_custom_frame() {
        // 1. Restored window: wparam=0 matches wparam=1 with 0 top caption inset and preserved sides/bottom.
        let restored = LiveCustomFrameHwnd::new(WS_OVERLAPPEDWINDOW);
        // SAFETY: read-only style query on a live test window owned by this thread.
        assert_eq!(unsafe { IsZoomed(restored.hwnd) }, 0, "restored window must not be zoomed");
        let restored_outer = RECT { left: 100, top: 60, right: 920, bottom: 680 };
        let (r_w0, r_w1) = calc_client_both(restored.hwnd, restored_outer);
        assert_eq!(r_w0, r_w1, "restored WM_NCCALCSIZE wparam=0 must match wparam=1");
        assert_eq!(r_w0[1], restored_outer.top, "restored wparam=0 must leave 0 top caption inset");
        assert!(
            r_w0[0] > restored_outer.left
                && r_w0[2] < restored_outer.right
                && r_w0[3] < restored_outer.bottom,
            "restored wparam=0 must keep invisible side and bottom sizing borders: {r_w0:?}",
        );

        // 2. Maximized window: wparam=0 matches wparam=1 (including frame thickness and taskbar fit).
        let maximized = LiveCustomFrameHwnd::new(WS_OVERLAPPEDWINDOW | WS_MAXIMIZE);
        // SAFETY: read-only style query on a live test window owned by this thread.
        assert_ne!(unsafe { IsZoomed(maximized.hwnd) }, 0, "maximized window must report IsZoomed");
        let max_outer = RECT { left: -8, top: -8, right: 1928, bottom: 1048 };
        let (m_w0, m_w1) = calc_client_both(maximized.hwnd, max_outer);
        assert_eq!(m_w0, m_w1, "maximized WM_NCCALCSIZE wparam=0 must match wparam=1");
        // SAFETY: read-only DPI query on a live test window owned by this thread.
        let dpi = unsafe { GetDpiForWindow(maximized.hwnd) };
        let thickness = frame_thickness(dpi);
        let std_top = borders(maximized.hwnd, dpi).top;
        assert!(
            m_w0[1] >= max_outer.top + thickness && m_w0[1] < max_outer.top + std_top,
            "maximized top {m_w0:?} must apply frame thickness ({thickness}) without standard caption ({std_top})",
        );
    }

    #[test]
    fn wm_getobject_suppresses_titlebar_proxy_only_when_framed() {
        let win = LiveCustomFrameHwnd::new(WS_OVERLAPPEDWINDOW);
        assert!(framed(win.hwnd), "WS_OVERLAPPEDWINDOW starts framed");
        win.probe.forwarded.borrow_mut().clear();

        let no_interface = E_NOINTERFACE as LRESULT;
        let sign_ext = OBJID_TITLEBAR as LPARAM;
        let zero_ext = (OBJID_TITLEBAR as u32) as usize as LPARAM;

        // 1. Framed custom window: both sign-extended (-2) and zero-extended (0xFFFF_FFFE)
        //    OBJID_TITLEBAR pass through Win32A11yHook and return E_NOINTERFACE from CustomFrame.
        // SAFETY: `win.hwnd` is live on this thread; `WM_GETOBJECT` takes scalar object IDs.
        unsafe {
            assert_eq!(
                SendMessageW(win.hwnd, WM_GETOBJECT, 0, sign_ext),
                no_interface,
                "sign-extended OBJID_TITLEBAR must return E_NOINTERFACE",
            );
            assert_eq!(
                SendMessageW(win.hwnd, WM_GETOBJECT, 0, zero_ext),
                no_interface,
                "zero-extended OBJID_TITLEBAR must return E_NOINTERFACE",
            );
        }
        assert!(
            win.probe.forwarded.borrow().is_empty(),
            "framed OBJID_TITLEBAR must not forward past CustomFrame",
        );

        // 2. Framed custom window: OBJID_CLIENT (-4) and UiaRootObjectId (-25) are handled by Win32A11yHook.
        let client_id = OBJID_CLIENT as LPARAM;
        let uia_root_id = UiaRootObjectId as LPARAM;
        // SAFETY: `win.hwnd` is live on this thread; `WM_GETOBJECT` takes scalar object IDs.
        unsafe {
            assert_ne!(
                SendMessageW(win.hwnd, WM_GETOBJECT, 0, client_id),
                no_interface,
                "OBJID_CLIENT must forward cleanly",
            );
            assert_ne!(
                SendMessageW(win.hwnd, WM_GETOBJECT, 0, uia_root_id),
                no_interface,
                "UiaRootObjectId must forward cleanly",
            );
        }
        assert_eq!(
            *win.probe.a11y_handled.borrow(),
            vec![client_id, uia_root_id],
            "OBJID_CLIENT and UiaRootObjectId must reach Win32A11yHook",
        );

        // 3. Unframed fullscreen mode (WS_CAPTION stripped): WM_GETOBJECT forwards cleanly.
        // SAFETY: `win.hwnd` is live on this thread; stripping `WS_CAPTION` simulates fullscreen.
        unsafe {
            let style = GetWindowLongPtrW(win.hwnd, GWL_STYLE) as u32;
            SetWindowLongPtrW(win.hwnd, GWL_STYLE, (style & !WS_CAPTION) as isize);
        }
        assert!(!framed(win.hwnd), "stripping WS_CAPTION enters unframed fullscreen mode");
        win.probe.forwarded.borrow_mut().clear();
        // SAFETY: `win.hwnd` is live on this thread; `WM_GETOBJECT` takes scalar object IDs.
        unsafe {
            assert_ne!(
                SendMessageW(win.hwnd, WM_GETOBJECT, 0, sign_ext),
                no_interface,
                "unframed fullscreen must forward sign-extended OBJID_TITLEBAR",
            );
            assert_ne!(
                SendMessageW(win.hwnd, WM_GETOBJECT, 0, zero_ext),
                no_interface,
                "unframed fullscreen must forward zero-extended OBJID_TITLEBAR",
            );
        }
        assert_eq!(
            *win.probe.forwarded.borrow(),
            vec![sign_ext, zero_ext],
            "unframed fullscreen must forward WM_GETOBJECT past CustomFrame",
        );
    }
}
