use std::cell::Cell;

use rune::{Color, Cursor, Cx, Drag, El, Env, GesturePhase, Key, KeyEvent, MagnifyEvent, Mods, Runtime, Tx, WheelEvent, col, el, row};
use rune_kit::{ImageZoom, Kit, Preview, SplitPane, Stage, StageZoom, image_zoom};

fn rect_of<S>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key}"))
        .rect
}

fn approx4(a: [f32; 4], b: [f32; 4]) -> bool {
    (0..4).all(|i| (a[i] - b[i]).abs() < 0.5)
}

#[test]
fn stage_build_auto_measures_flex_pane_resizes_and_avoids_rebuild_loops() {
    struct App {
        zoom: StageZoom,
        sidebar_w: f32,
        builds: Cell<u32>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        s.builds.set(s.builds.get() + 1);
        let stage = Stage::new(
            |s: &mut App| &mut s.zoom,
            [1600.0, 1200.0],
            el().key("stage-picture").fill(Color::WHITE),
        )
        .build_auto(&s.zoom, &Kit::neutral(true));
        row()
            .w_full()
            .h_full()
            .child(el().key("sidebar").w(s.sidebar_w).h_full())
            .child(stage)
    }

    let mut rt = Runtime::new(
        App { zoom: StageZoom::new(), sidebar_w: 200.0, builds: Cell::new(0) },
        view,
        (600.0, 300.0),
        Env::new(true, 1.0),
    );
    // Frame 0 lays out the 400x300 flex pane; Frame 1 delivers on_layout and rebuilds once.
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.zoom.measured_size(), Some([400.0, 300.0]));
    let stage_rect = rect_of(&rt, "artifact-stage");
    assert!(approx4(stage_rect, [200.0, 0.0, 400.0, 300.0]), "stage rect: {stage_rect:?}");
    let fitted = rect_of(&rt, "stage-picture");
    assert!(approx4(fitted, [232.0, 24.0, 336.0, 252.0]), "fitted rect: {fitted:?}");

    // Settled frames perform zero extra builds (no rebuild loop).
    let settled_builds = rt.state.builds.get();
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.builds.get(), settled_builds, "build_auto must not loop on unchanged size");

    // Display-scale change rebuilds once for DPI; its unchanged-size layout report stays live_only.
    rt.set_viewport((600.0, 300.0), 2.0);
    rt.frame(1.0 / 60.0);
    let after_scale_builds = rt.state.builds.get();
    rt.check_live_only(false);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.builds.get(), after_scale_builds, "scale-only layout report must not rebuild");
    rt.check_live_only(true);
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());

    // Resizing the flex pane re-measures once and updates the fitted image rect.
    rt.update(|s, tx| {
        s.sidebar_w = 300.0;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.zoom.measured_size(), Some([300.0, 300.0]));
    // 1600x1200 in 300x300 (24pt padding => 252x252 box): fit = 252/1600 = 0.1575 => 252x189.
    let resized = rect_of(&rt, "stage-picture");
    assert!(approx4(resized, [324.0, 55.5, 252.0, 189.0]), "resized rect: {resized:?}");
    let after_resize_builds = rt.state.builds.get();
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.builds.get(), after_resize_builds, "resized build_auto must settle");

    // Zoom + wheel pan inside build_auto still moves pan_live with zero view builds.
    rt.update(|s, tx| s.zoom.zoom_by(2.0, tx));
    rt.frame(1.0 / 60.0);
    let zoomed_start = rect_of(&rt, "stage-picture");
    let before_pan_builds = rt.state.builds.get();
    rt.check_live_only(false);
    rt.wheel_event(WheelEvent::new(25.0, -15.0).at(450.0, 150.0));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.builds.get(), before_pan_builds, "wheel pan on build_auto stage skips view build");
    let panned = rect_of(&rt, "stage-picture");
    assert!(
        approx4(panned, [zoomed_start[0] + 25.0, zoomed_start[1] - 15.0, zoomed_start[2], zoomed_start[3]]),
        "panned rect: {panned:?} vs {zoomed_start:?}",
    );
}

#[test]
fn stage_build_auto_embeds_inside_resizable_split_pane() {
    struct App {
        ratio: f32,
        zoom: StageZoom,
        builds: Cell<u32>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        s.builds.set(s.builds.get() + 1);
        let k = Kit::neutral(true);
        let stage = Stage::new(
            |s: &mut App| &mut s.zoom,
            [1600.0, 1200.0],
            el().key("split-picture").fill(Color::WHITE),
        )
        .build_auto(&s.zoom, &k);
        el().w_full().h_full().child(
            SplitPane::horizontal(s.ratio, el().key("left-pane"), stage)
                .key("doc-split")
                .build(&k),
        )
    }

    let mut rt = Runtime::new(
        App { ratio: 0.4, zoom: StageZoom::new(), builds: Cell::new(0) },
        view,
        (1000.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    let pane = rect_of(&rt, "artifact-stage");
    let measured = rt.state.zoom.measured_size().expect("split pane stage measured");
    assert!((measured[0] - pane[2]).abs() < 0.5 && (measured[1] - pane[3]).abs() < 0.5);
    let settled = rt.state.builds.get();
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.builds.get(), settled);

    // Adjust split ratio and verify stage re-measures to the new pane width and settles.
    rt.update(|s, tx| {
        s.ratio = 0.6;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    let pane2 = rect_of(&rt, "artifact-stage");
    let measured2 = rt.state.zoom.measured_size().expect("resized split pane stage measured");
    assert!(measured2[0] < measured[0] - 100.0, "stage width must shrink: {measured:?} -> {measured2:?}");
    assert!((measured2[0] - pane2[2]).abs() < 0.5 && (measured2[1] - pane2[3]).abs() < 0.5);
    let settled2 = rt.state.builds.get();
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.builds.get(), settled2);
}

#[test]
fn preview_build_auto_measures_flex_pane_resizes_and_preserves_size_across_reset() {
    struct App {
        zoom: ImageZoom,
        header_h: f32,
        builds: Cell<u32>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        s.builds.set(s.builds.get() + 1);
        let preview = Preview::new(
            |s: &mut App| &mut s.zoom,
            [1600.0, 1200.0],
            el().key("picture").fill(Color::WHITE),
        )
        .build_auto(&s.zoom, &Kit::neutral(true), true);
        col()
            .w_full()
            .h_full()
            .child(el().key("header").w_full().h(s.header_h))
            .child(preview)
    }

    let mut rt = Runtime::new(
        App { zoom: ImageZoom::new(), header_h: 100.0, builds: Cell::new(0) },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.zoom.measured_size(), Some([800.0, 500.0]));
    let root_r = rect_of(&rt, image_zoom::KEY);
    assert!(approx4(root_r, [0.0, 100.0, 800.0, 500.0]), "preview flex root: {root_r:?}");
    let pic_r = rect_of(&rt, "picture");
    assert!(pic_r[2] > 300.0 && pic_r[3] > 200.0, "preview image must measure to pane: {pic_r:?}");

    // Settled frames trigger zero extra builds.
    let settled = rt.state.builds.get();
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.builds.get(), settled, "Preview::build_auto must not loop");

    // Scale-only layout report triggers zero extra builds after the scale-change frame.
    rt.set_viewport((800.0, 600.0), 2.0);
    rt.frame(1.0 / 60.0);
    let after_scale_builds = rt.state.builds.get();
    rt.check_live_only(false);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.builds.get(), after_scale_builds);
    rt.check_live_only(true);
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());

    // Shrinking the flex pane updates measured_size and image rect, then settles.
    rt.update(|s, tx| {
        s.header_h = 220.0;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.zoom.measured_size(), Some([800.0, 380.0]));
    let shrunk_r = rect_of(&rt, "picture");
    assert!(shrunk_r[3] < pic_r[3] - 50.0, "image must shrink with pane: {pic_r:?} -> {shrunk_r:?}");
    let settled2 = rt.state.builds.get();
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.builds.get(), settled2);

    // Switching images in place via reset() preserves measured_size so image stays fitted.
    rt.update(|s, tx| s.zoom.zoom_in(tx));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.zoom.zoomed());
    rt.update(|s, tx| {
        s.zoom.reset();
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.zoom.zoomed());
    assert_eq!(rt.state.zoom.measured_size(), Some([800.0, 380.0]));
    let after_reset = rect_of(&rt, "picture");
    assert!(approx4(after_reset, shrunk_r), "reset must keep fitted rect: {after_reset:?} vs {shrunk_r:?}");
}

#[test]
fn custom_chrome_can_drive_image_zoom_and_stage_zoom_engines_publicly() {
    // 1. Custom chrome preview over ImageZoom's public engine methods and custom keyboard shortcuts.
    struct CustomPreviewApp {
        zoom: ImageZoom,
        closed: bool,
        builds: Cell<u32>,
    }

    fn custom_preview_view(s: &CustomPreviewApp, _: &mut Cx<CustomPreviewApp>) -> El {
        s.builds.set(s.builds.get() + 1);
        s.zoom.set_reduced_motion(true);
        let (body, fitted) = s.zoom.measure([800.0, 600.0], [1600.0, 1200.0], 48.0);
        let [x, y, w, h] = s.zoom.image_base_rect(body, fitted);
        let image = el()
            .key("custom-preview-img")
            .absolute(x, y)
            .size(w, h)
            .live_offset(s.zoom.pan_live())
            .fill(Color::WHITE)
            .instant_changes();
        let body_el = el()
            .key("custom-preview-body")
            .absolute(body[0], body[1])
            .size(body[2], body[3])
            .on_drag(|s: &mut CustomPreviewApp, d: &mut Drag, tx: &mut Tx| {
                if s.zoom.press(d, true, tx) {
                    s.closed = true;
                }
            })
            .on_wheel(|s: &mut CustomPreviewApp, ev, tx| s.zoom.wheel(ev, tx))
            .on_magnify(|s: &mut CustomPreviewApp, ev, tx| s.zoom.magnify(ev, tx))
            .child(image);
        el().key(image_zoom::KEY)
            .w_full()
            .h_full()
            .focusable(true)
            .on_key(|s: &mut CustomPreviewApp, ev: &KeyEvent, tx: &mut Tx| {
                if matches!(ev.key, Key::Right) {
                    s.zoom.pan_by([30.0, -20.0], tx);
                    return true;
                }
                match s.zoom.key(ev, tx) {
                    Some(true) => {
                        s.closed = true;
                        true
                    }
                    Some(false) => true,
                    None => false,
                }
            })
            .child(body_el)
    }

    let mut rt = Runtime::new(
        CustomPreviewApp { zoom: ImageZoom::new(), closed: false, builds: Cell::new(0) },
        custom_preview_view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.state.zoom.can_zoom_in() && !rt.state.zoom.can_zoom_out());

    // Custom action: 1:1 actual_size, then custom keyboard shortcut pan_by with zero view rebuild.
    rt.update(|s, tx| {
        tx.focus(image_zoom::KEY, false);
        s.zoom.actual_size(tx);
    });
    rt.frame(0.1);
    assert_eq!(rt.state.zoom.level(), 100);
    let before_pan = rect_of(&rt, "custom-preview-img");
    let builds_before_pan = rt.state.builds.get();
    rt.check_live_only(false);
    rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    rt.frame(0.2);
    assert_eq!(rt.state.builds.get(), builds_before_pan, "ImageZoom::pan_by stays live_only");
    let after_pan = rect_of(&rt, "custom-preview-img");
    assert!(
        approx4(after_pan, [before_pan[0] + 30.0, before_pan[1] - 20.0, before_pan[2], before_pan[3]]),
        "custom preview pan_by rect: {after_pan:?} vs {before_pan:?}",
    );

    // Keyboard Escape fits first, then closes.
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.3);
    assert!(!rt.state.zoom.zoomed() && !rt.state.closed);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.4);
    assert!(rt.state.closed);

    // 2. Custom chrome stage over StageZoom's public engine methods and custom keyboard shortcuts.
    struct CustomStageApp {
        zoom: StageZoom,
        builds: Cell<u32>,
    }

    fn custom_stage_view(s: &CustomStageApp, _: &mut Cx<CustomStageApp>) -> El {
        s.builds.set(s.builds.get() + 1);
        let [x, y, w, h] = s.zoom.measure([400.0, 300.0], [1600.0, 1200.0], false);
        let cursor = match (s.zoom.zoomed(), s.zoom.panning()) {
            (true, true) => Cursor::Grabbing,
            (true, false) => Cursor::Grab,
            _ => Cursor::Default,
        };
        let image = el()
            .key("custom-stage-img")
            .absolute(x, y)
            .size(w, h)
            .live_offset(s.zoom.pan_live())
            .cursor(cursor)
            .fill(Color::WHITE)
            .on_drag(|s: &mut CustomStageApp, d: &mut Drag, tx: &mut Tx| s.zoom.drag(d, tx));
        el().key("custom-stage")
            .w_full()
            .h_full()
            .focusable(true)
            .clip_soft(0.0)
            .on_key(|s: &mut CustomStageApp, ev: &KeyEvent, tx: &mut Tx| {
                if matches!(ev.key, Key::Right) {
                    s.zoom.pan_by([40.0, -25.0], tx);
                    return true;
                }
                false
            })
            .on_wheel(|s: &mut CustomStageApp, ev, tx| s.zoom.wheel(ev, tx))
            .on_magnify(|s: &mut CustomStageApp, ev, tx| s.zoom.magnify(ev, tx))
            .child(image)
    }

    let mut rt = Runtime::new(
        CustomStageApp { zoom: StageZoom::new(), builds: Cell::new(0) },
        custom_stage_view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(approx4(rect_of(&rt, "custom-stage-img"), [32.0, 24.0, 336.0, 252.0]));

    // Drive StageZoom via public zoom_at, keyboard pan_by (live_only), and fit.
    rt.update(|s, tx| {
        tx.focus("custom-stage", false);
        s.zoom.zoom_at(2.0, [200.0, 150.0], tx);
    });
    rt.frame(0.1);
    let zoomed = rect_of(&rt, "custom-stage-img");
    assert!(approx4(zoomed, [-136.0, -102.0, 672.0, 504.0]));
    rt.check_live_only(false);
    let builds_before = rt.state.builds.get();
    rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    rt.frame(0.2);
    assert_eq!(rt.state.builds.get(), builds_before, "StageZoom::pan_by stays live_only");
    assert!(approx4(rect_of(&rt, "custom-stage-img"), [-96.0, -127.0, 672.0, 504.0]));

    rt.update(|s, tx| s.zoom.fit(tx));
    rt.frame(0.3);
    assert!(!rt.state.zoom.zoomed());
    assert!(approx4(rect_of(&rt, "custom-stage-img"), [32.0, 24.0, 336.0, 252.0]));
}

#[test]
fn stage_new_opt_reexport_handles_live_replaced_and_absent_slots() {
    struct Slot {
        slot_id: u64,
        zoom: StageZoom,
    }
    struct App {
        slot: Option<Slot>,
        fallback: StageZoom,
        outer_wheel: usize,
        outer_magnify: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let (expected, zoom) = match &s.slot {
            Some(slot) => (Some(slot.slot_id), &slot.zoom),
            None => (None, &s.fallback),
        };
        let stage = Stage::new_opt(
            move |s: &mut App| {
                let id = expected?;
                s.slot.as_mut().filter(|st| st.slot_id == id).map(|st| &mut st.zoom)
            },
            [1600.0, 1200.0],
            el().key("opt-stage-picture").fill(Color::WHITE),
        )
        .build_auto(zoom, &Kit::neutral(true));
        col()
            .w_full()
            .h_full()
            .on_wheel(|s: &mut App, _, _| {
                s.outer_wheel += 1;
                true
            })
            .on_magnify(|s: &mut App, _, _| {
                s.outer_magnify += 1;
                true
            })
            .child(stage)
    }

    let mut rt = Runtime::new(
        App {
            slot: Some(Slot { slot_id: 1, zoom: StageZoom::new() }),
            fallback: StageZoom::new(),
            outer_wheel: 0,
            outer_magnify: 0,
        },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.slot.as_ref().unwrap().zoom.measured_size(), Some([400.0, 300.0]));

    rt.pointer_down(200.0, 150.0);
    rt.update(|s, _| s.slot = Some(Slot { slot_id: 2, zoom: StageZoom::new() }));
    rt.pointer_up(200.0, 150.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.slot.as_ref().unwrap().zoom.scale(), 1.0);

    rt.update(|s, _| s.slot = None);
    rt.frame(1.0 / 60.0);
    let cmd = Mods { cmd: true, ..Mods::default() };
    rt.wheel_event(WheelEvent::new(0.0, -10.0).at(200.0, 150.0).mods(cmd));
    rt.magnify_event(MagnifyEvent::new(0.2).at(200.0, 150.0).phase(GesturePhase::Began).wheel(true));
    rt.frame(1.0 / 60.0);
    rt.frame(0.3);
    assert_eq!((rt.state.outer_wheel, rt.state.outer_magnify), (1, 1));
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());
}
