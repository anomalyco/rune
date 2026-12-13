use crate::{Cx, El, Env, Runtime, col, el, memo, text};

struct State {
    large: bool,
    tick: u32,
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    if s.large {
        col().key("doc").size(800.0, 600.0).children((0..1500).map(|i| {
            memo(format!("row-{i}"), i, move || {
                el().key(format!("r{i}")).h(20.0).child(text(format!("Line number {i} in document")))
            })
        }))
    } else {
        col()
            .key("start")
            .size(800.0, 600.0)
            .child(text(format!("Start page ({})", s.tick)).key("title"))
    }
}

#[test]
fn runtime_rest_shrinks_retained_tables_prunes_exited_paths_and_preserves_paint_keep() {
    let mut rt = Runtime::new(State { large: true, tick: 0 }, view, (800.0, 600.0), Env::new(true, 1.0));
    #[cfg(debug_assertions)]
    rt.set_paint_keep_strict(true);
    rt.a11y_activate("Test");
    rt.frame(0.0);
    let _ = rt.a11y_update();
    assert!(rt.tree.nodes.len() > 1500);
    assert!(rt.tree.path_ids.len() > 1500);

    // Switch to the small start page and let exits finish.
    rt.update(|s, _| s.large = false);
    for _ in 0..120 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    let _ = rt.a11y_update();
    assert!(rt.tree.nodes.len() < 10);

    rt.rest();
    assert!(rt.tree.path_ids.len() <= 16, "exited paths pruned: {}", rt.tree.path_ids.len());
    assert!(rt.tree.nodes.capacity() <= 128, "nodes capacity shrank: {}", rt.tree.nodes.capacity());
    assert!(rt.tree.spare_nodes.capacity() <= 128, "spare_nodes shrank: {}", rt.tree.spare_nodes.capacity());
    assert!(rt.paint.inh_scratch.capacity() <= 128, "inh_scratch shrank: {}", rt.paint.inh_scratch.capacity());
    assert!(rt.text.cached_layout_count() <= 2, "only start-page layout kept: {}", rt.text.cached_layout_count());

    // Subsequent frame must render cleanly with zero PaintKeep self-check mismatches (strict mode).
    let before_inst = rt.instances.len();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.instances.len(), before_inst);

    // Mutating the start page after rest still commits and paints cleanly.
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    assert!(!rt.instances.is_empty());
}

fn solid_pixels(rgba: [u8; 4]) -> crate::Pixels {
    let p = crate::Pixels::new();
    p.set(8, 8, rgba.repeat(64));
    p
}

#[test]
fn hidden_rest_drops_pixels_across_elements_memos_pills_menus_and_virtual_lists() {
    use std::sync::Arc;
    use crate::{GrowthSpec, Image, ImageMenu, InlineImage, PillStyle, Pixels, ScrollSpec, TextEdit, TextStyle, text_input};
    use crate::image::ImageCache;

    struct ImgState {
        direct: Vec<Pixels>,
        memo_px: Option<Pixels>,
        clipped_memo_px: Option<Pixels>,
        pill_px: Option<Pixels>,
        inline_px: Option<Pixels>,
        pill_fn_px: Option<Pixels>,
        menu_img: Option<Image>,
        virtual_px: Option<Pixels>,
        edit: TextEdit,
    }

    fn img_view(s: &ImgState, _: &mut Cx<ImgState>) -> El {
        let mut root = col().key("root").size(200.0, 200.0);
        for (i, px) in s.direct.iter().enumerate() {
            root = root.child(el().key(format!("thumb-{i}")).size(16.0, 16.0).pixels(px));
        }
        if let Some(px) = &s.memo_px {
            let px = px.clone();
            root = root.child(memo("memo-thumb", 1u64, move || el().key("m").size(16.0, 16.0).pixels(&px)));
        }
        if let Some(px) = &s.clipped_memo_px {
            let px = px.clone();
            root = root.child(
                el().key("zero-clip")
                    .size(0.0, 0.0)
                    .child(memo("clipped-memo", 1u64, move || el().key("cm").size(0.0, 0.0).pixels(&px))),
            );
        }
        if let Some(px) = &s.pill_px {
            root = root.child(text("p").key("pill-el").pill_with_image(0..1, PillStyle::default(), px.clone()));
        }
        if let Some(px) = &s.inline_px {
            root = root.child(text("i").key("inline-el").inline_image(0..1, InlineImage::new(px.clone(), 8.0, 8.0, 0.0)));
        }
        if let Some(px) = &s.pill_fn_px {
            let px = px.clone();
            root = root.child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .key("field")
                    .size(100.0, 24.0)
                    .pill_image(move |_| Some(px.clone())),
            );
        }
        if let Some(img) = &s.menu_img {
            root = root.child(el().key("menu-el").size(16.0, 16.0).pixels(img.pixels()).image_menu(ImageMenu::new(img)));
        }
        if let Some(px) = &s.virtual_px {
            let rows: Vec<El> = (0..40)
                .map(|i| {
                    let row = el().key(format!("vrow-{i}")).h(30.0);
                    if i == 39 { row.pixels(px) } else { row.child(text(format!("row {i}"))) }
                })
                .collect();
            root = root.child(
                col().key("vscroll")
                    .size(100.0, 60.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(col().key("vlist").growth(GrowthSpec::default()).virtualize(30.0).children(rows)),
            );
        }
        root
    }

    let cache = ImageCache::new(Arc::new(|| {}));
    let menu_img = cache.rgba(8, 8, [10, 20, 30, 255].repeat(64));
    let direct: Vec<Pixels> = (0..6).map(|i| solid_pixels([i as u8 * 30, 100, 200, 255])).collect();
    let memo_px = solid_pixels([200, 40, 20, 255]);
    let clipped_memo_px = solid_pixels([20, 200, 40, 255]);
    let pill_px = solid_pixels([20, 40, 200, 255]);
    let inline_px = solid_pixels([200, 200, 20, 255]);
    let pill_fn_px = solid_pixels([200, 20, 200, 255]);
    let virtual_px = solid_pixels([20, 200, 200, 255]);

    let mut weaks: Vec<(&'static str, std::sync::Weak<_>)> = direct
        .iter()
        .map(|p| ("direct", Arc::downgrade(&p.source)))
        .collect();
    weaks.extend([
        ("memo", Arc::downgrade(&memo_px.source)),
        ("clipped_memo", Arc::downgrade(&clipped_memo_px.source)),
        ("pill", Arc::downgrade(&pill_px.source)),
        ("inline", Arc::downgrade(&inline_px.source)),
        ("pill_fn", Arc::downgrade(&pill_fn_px.source)),
        ("menu_img", Arc::downgrade(&menu_img.pixels().source)),
        ("virtual", Arc::downgrade(&virtual_px.source)),
    ]);

    let state = ImgState {
        direct,
        memo_px: Some(memo_px),
        clipped_memo_px: Some(clipped_memo_px),
        pill_px: Some(pill_px),
        inline_px: Some(inline_px),
        pill_fn_px: Some(pill_fn_px),
        menu_img: Some(menu_img),
        virtual_px: Some(virtual_px),
        edit: TextEdit::new(""),
    };
    let mut rt = Runtime::new(state, img_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(!rt.images.pages.is_empty(), "visible frame populated image atlas pages");

    // Visible idle rest must keep visible images resident.
    rt.rest();
    assert!(!rt.images.pages.is_empty(), "visible rest keeps displayed image pages");
    assert!(Arc::strong_count(&rt.state.direct[0].source) > 1, "visible tree keeps its Pixels clones");

    // Hide + rest releases Rune's Pixels references and CPU atlas pages without needing another frame.
    rt.set_live_visible(false);
    rt.rest();
    assert!(rt.images.pages.is_empty(), "hidden rest drops CPU image atlas pages");
    assert!(rt.stale(), "hidden rest marks view dirty so the next show rebuilds images");

    // App drops all of its own Pixels/Image handles while hidden (without even calling update/frame).
    rt.state.direct.clear();
    rt.state.memo_px = None;
    rt.state.clipped_memo_px = None;
    rt.state.pill_px = None;
    rt.state.inline_px = None;
    rt.state.pill_fn_px = None;
    rt.state.menu_img = None;
    rt.state.virtual_px = None;
    drop(cache);

    for (label, weak) in &weaks {
        assert!(weak.upgrade().is_none(), "hidden window must not pin {label} Pixels after app drops it");
    }

    // Keeping a Pixels across hide -> show with unchanged state rebuilds and re-uploads cleanly.
    let kept = solid_pixels([12, 180, 90, 255]);
    rt.state.direct.push(kept);
    rt.set_live_visible(true);
    rt.frame(0.0);
    assert!(!rt.images.pages.is_empty());
    assert!(rt.instances.iter().any(|i| i.params[1] == crate::render::KIND_IMAGE));

    rt.set_live_visible(false);
    rt.rest();
    assert!(rt.images.pages.is_empty());
    assert_eq!(Arc::strong_count(&rt.state.direct[0].source), 1, "only app state holds Pixels while hidden");

    rt.set_live_visible(true);
    rt.frame(0.0);
    assert!(!rt.images.pages.is_empty(), "showing again rebuilds and re-uploads kept Pixels");
    assert!(rt.instances.iter().any(|i| i.params[1] == crate::render::KIND_IMAGE));
}

#[test]
fn hidden_state_change_via_update_or_poll_drops_pixels_without_rebuilding_view() {
    use std::sync::Arc;
    use crate::Pixels;

    struct Thumbs {
        items: Vec<Pixels>,
        clear_in_poll: bool,
    }
    fn thumb_view(s: &Thumbs, _: &mut Cx<Thumbs>) -> El {
        let mut root = col().key("grid").size(200.0, 200.0);
        for (i, px) in s.items.iter().enumerate() {
            root = root.child(el().key(format!("t{i}")).size(20.0, 20.0).pixels(px));
        }
        root
    }

    // 1. App drops its Pixels through Runtime::update while hidden (even without rest()).
    let thumbs: Vec<Pixels> = (0..4).map(|i| solid_pixels([i as u8 * 40, 80, 160, 255])).collect();
    let weaks: Vec<_> = thumbs.iter().map(|p| Arc::downgrade(&p.source)).collect();
    let mut rt = Runtime::new(Thumbs { items: thumbs, clear_in_poll: false }, thumb_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(!rt.images.pages.is_empty());

    rt.set_live_visible(false);
    let commits_before = rt.stats.commits;
    rt.update(|s, _| s.items.clear());
    assert_eq!(rt.stats.commits, commits_before, "hidden update does not rebuild the view");
    assert!(rt.images.pages.is_empty(), "hidden state change drops CPU atlas pages");
    for (i, w) in weaks.iter().enumerate() {
        assert!(w.upgrade().is_none(), "thumbnail {i} freed immediately on hidden update");
    }

    // 2. App drops its Pixels inside poll during hidden_wake while hidden.
    let thumbs2: Vec<Pixels> = (0..4).map(|i| solid_pixels([160, i as u8 * 40, 80, 255])).collect();
    let weaks2: Vec<_> = thumbs2.iter().map(|p| Arc::downgrade(&p.source)).collect();
    rt.set_live_visible(true);
    rt.update(|s, _| {
        s.items = thumbs2;
        s.clear_in_poll = false;
    });
    rt.frame(0.0);
    assert!(!rt.images.pages.is_empty());

    rt.poll = Some(|s, _, _| {
        if s.clear_in_poll && !s.items.is_empty() {
            s.items.clear();
            return true;
        }
        false
    });
    rt.set_live_visible(false);
    rt.state.clear_in_poll = true;
    let commits_before = rt.stats.commits;
    assert!(rt.hidden_wake(), "poll reported state change");
    assert_eq!(rt.stats.commits, commits_before, "hidden poll does not rebuild the view");
    assert!(rt.images.pages.is_empty(), "hidden poll state change drops CPU atlas pages");
    for (i, w) in weaks2.iter().enumerate() {
        assert!(w.upgrade().is_none(), "thumbnail {i} freed immediately on hidden poll");
    }
}

#[test]
fn hidden_rest_without_images_leaves_memos_and_dirty_untouched() {
    let mut rt = Runtime::new(State { large: false, tick: 0 }, view, (800.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(!rt.stale());

    rt.set_live_visible(false);
    rt.rest();
    assert!(!rt.stale(), "image-free hidden rest must not force a rebuild on show");

    // Also with memos (still no images).
    let mut rt_m = Runtime::new(State { large: true, tick: 0 }, view, (800.0, 600.0), Env::new(true, 1.0));
    rt_m.frame(0.0);
    let memos_before = rt_m.commit.memo_len();
    assert!(memos_before > 0);
    rt_m.set_live_visible(false);
    rt_m.rest();
    assert!(!rt_m.stale(), "image-free memoized hidden rest must not mark view dirty");
    assert_eq!(rt_m.commit.memo_len(), memos_before, "image-free memos stay cached across hidden rest");
}

#[test]
fn hidden_rest_drops_pill_inline_image_closures_across_tree_spare_memo_and_virtual_inputs() {
    use std::sync::Arc;
    use crate::{GrowthSpec, InlineImage, Pixels, ScrollSpec, TextEdit, TextStyle, text_input};

    struct PillInlineState {
        live_px: Option<Pixels>,
        memo_px: Option<Pixels>,
        spare_px: Option<Pixels>,
        virt_px: Option<Pixels>,
        tick: u64,
        edit: TextEdit,
    }

    fn pill_inline_view(s: &PillInlineState, _: &mut Cx<PillInlineState>) -> El {
        let mut root = col().key("root").size(200.0, 200.0).child(text(format!("{}", s.tick)));
        if let Some(px) = &s.live_px {
            let px = px.clone();
            root = root.child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .key("live-in")
                    .size(120.0, 24.0)
                    .pill_inline_image(move |_| Some(InlineImage::new(px.clone(), 8.0, 8.0, 0.0))),
            );
        }
        if let Some(px) = &s.memo_px {
            let px = px.clone();
            let edit = s.edit.clone();
            root = root.child(memo("memo-pill-inline", 1u64, move || {
                let px = px.clone();
                text_input(&edit, TextStyle::new(14.0, 400.0))
                    .key("memo-in")
                    .size(120.0, 24.0)
                    .pill_inline_image(move |_| Some(InlineImage::new(px.clone(), 8.0, 8.0, 0.0)))
            }));
        }
        if let Some(px) = &s.spare_px {
            let px = px.clone();
            root = root.child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .key("spare-in")
                    .size(120.0, 24.0)
                    .pill_inline_image(move |_| Some(InlineImage::new(px.clone(), 8.0, 8.0, 0.0))),
            );
        }
        if let Some(px) = &s.virt_px {
            let rows: Vec<El> = (0..30)
                .map(|i| {
                    if i == 29 {
                        let px = px.clone();
                        text_input(&s.edit, TextStyle::new(14.0, 400.0))
                            .key(format!("vr-{i}"))
                            .size(100.0, 24.0)
                            .pill_inline_image(move |_| Some(InlineImage::new(px.clone(), 8.0, 8.0, 0.0)))
                    } else {
                        el().key(format!("vr-{i}")).h(24.0).child(text(format!("r{i}")))
                    }
                })
                .collect();
            root = root.child(
                col().key("vs")
                    .size(120.0, 48.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(col().key("vl").growth(GrowthSpec::default()).virtualize(24.0).children(rows)),
            );
        }
        root
    }

    let live_px = solid_pixels([250, 10, 20, 255]);
    let memo_px = solid_pixels([10, 250, 20, 255]);
    let spare_px = solid_pixels([10, 20, 250, 255]);
    let virt_px = solid_pixels([250, 250, 10, 255]);
    let weaks = [
        ("live_pill_inline", Arc::downgrade(&live_px.source)),
        ("memo_pill_inline", Arc::downgrade(&memo_px.source)),
        ("spare_pill_inline", Arc::downgrade(&spare_px.source)),
        ("virt_pill_inline", Arc::downgrade(&virt_px.source)),
    ];

    let mut edit = TextEdit::new("");
    edit.insert_pill("a", "@a");
    let mut rt = Runtime::new(
        PillInlineState {
            live_px: Some(live_px),
            memo_px: Some(memo_px),
            spare_px: Some(spare_px),
            virt_px: Some(virt_px),
            tick: 0,
            edit,
        },
        pill_inline_view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    // Unmount `spare_px` in a second commit so its old `Node` lands in `spare_nodes`, then drop all on hide+rest.
    rt.update(|s, tx| {
        s.spare_px = None;
        s.tick += 1;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);

    rt.set_live_visible(false);
    rt.rest();
    rt.state.live_px = None;
    rt.state.memo_px = None;
    rt.state.virt_px = None;

    for (label, weak) in &weaks {
        assert!(weak.upgrade().is_none(), "hidden rest must release {label} Pixels closure");
    }
}

#[test]
fn rest_shrinks_motion_and_paint_collections_and_prunes_dead_entries() {
    use crate::runtime::paint_state::MAX_UNRESOLVED_ANCHOR_WARNINGS;
    use rune_motion::NodeId;

    let mut rt = Runtime::new(State { large: true, tick: 0 }, view, (800.0, 600.0), Env::new(true, 1.0));
    rt.paint.enable_paint_rank();
    rt.frame(0.0);

    let dead_id = NodeId(999_999_999);

    rt.update(|s, tx| {
        s.large = false;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);

    let live_id = rt.tree.nodes[0].id;
    let live_path = rt.tree.nodes[0].path.clone();
    rt.motion.bloat_for_rest_test(live_id, live_path.to_string(), dead_id);
    rt.paint.reserve_element_shaders_for_test(512);
    rt.paint.edge_top.reserve(512);
    rt.paint.edge_top.insert(live_id, 12.0);
    rt.paint.edge_top.insert(dead_id, 24.0);
    for k in 0..300 {
        rt.paint.unresolved_anchor_warnings.insert((format!("dead/overlay/{k}"), "missing".to_owned()));
        rt.paint.unresolved_anchor_warnings.insert((live_path.to_string(), format!("k-{k}")));
    }
    rt.rest();

    let (fly_cap, grow_cap, rev_cap, match_cap, scratch_cap, has_live_fold) =
        rt.motion.rest_test_state(live_id);
    let (_, _, _, _, _, has_dead_fold) = rt.motion.rest_test_state(dead_id);
    assert!(fly_cap <= 32);
    assert!(grow_cap < 128);
    assert!(rev_cap < 128);
    assert!(match_cap <= 32);
    assert!(scratch_cap <= 64);
    assert!(has_live_fold);
    assert!(!has_dead_fold);

    let (shader_cap, rank_cap) = rt.paint.shader_and_rank_capacities();
    assert!(shader_cap <= 32);
    assert!(rank_cap.unwrap() <= 128);
    assert_eq!(rt.paint.edge_top.get(&live_id), Some(&12.0));
    assert!(!rt.paint.edge_top.contains_key(&dead_id));
    assert!(rt.paint.edge_top.capacity() < 128);
    assert!(rt.paint.unresolved_anchor_warnings.len() <= MAX_UNRESOLVED_ANCHOR_WARNINGS);
    assert!(
        rt.paint.unresolved_anchor_warnings.iter().all(|(p, _)| p == &live_path),
        "dead overlay paths must be pruned from unresolved_anchor_warnings on rest"
    );
}

#[test]
fn runtime_trim_unused_reclaims_caches_without_dirtying_view_or_stopping_loops() {
    use crate::pixels::{Backing, Pixels};

    struct SpinState {
        large: bool,
        pinned: Pixels,
        stale: Vec<Pixels>,
    }

    fn spin_view(s: &SpinState, _: &mut Cx<SpinState>) -> El {
        if s.large {
            col().key("big").size(800.0, 600.0)
                .child(el().key("pin").size(32.0, 32.0).pixels(&s.pinned))
                .children(s.stale.iter().enumerate().map(|(i, px)| {
                    el().key(format!("img-{i}")).size(256.0, 256.0).pixels(px)
                }))
                .children((0..400).map(|i| {
                    memo(format!("m-{i}"), i, move || {
                        el().h(18.0).child(text(format!("Transient stream line {i}")))
                    })
                }))
        } else {
            col().key("small").size(800.0, 600.0)
                .child(el().key("pin").size(32.0, 32.0).pixels(&s.pinned))
                .child(text("Thinking...").key("status"))
                .child(
                    el().key("spinner")
                        .size(16.0, 16.0)
                        .fill(crate::Color::WHITE)
                        .looping(crate::LoopSpec::rotation(1.0)),
                )
        }
    }

    let pinned = Pixels::new();
    pinned.set(32, 32, [20, 220, 80, 255].repeat(32 * 32));
    let pinned_check = pinned.clone();
    let stale: Vec<Pixels> = (0..12)
        .map(|i| {
            let p = Pixels::new();
            p.set(256, 256, [i as u8 * 15, 60, 180, 255].repeat(256 * 256));
            p
        })
        .collect();
    let stale_check = stale[0].clone();

    let mut rt = Runtime::new(
        SpinState { large: true, pinned, stale },
        spin_view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.core_mut().images.set_backing(Backing::Gpu);
    #[cfg(debug_assertions)]
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    assert!(rt.core().text.cached_layout_count() >= 400);
    assert!(rt.core().tree.path_ids.len() >= 400);

    // Switch to the compact view and let default exits finish while the spinner loop keeps running.
    rt.update(|s, _| s.large = false);
    for _ in 0..120 {
        assert!(rt.frame(1.0 / 60.0), "spinner loop keeps window animating");
    }
    assert!(rt.core().tree.nodes.len() < 16, "exits finished before active trim");
    assert!(rt.core().text.cached_layout_count() >= 400, "stale layouts stayed cached while continuously drawing");
    let commits_before = rt.stats.commits;
    let page0_height = rt.core().images.pages[0].height;
    let memo_before = rt.core().commit.memo_len();
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    assert_eq!(
        memo_before, 400,
        "desktop cold memos stay warm up to COLD_MAX_ENTRIES (2048) within COLD_GRACE_COMMITS: {memo_before}",
    );
    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    assert!((200..=256).contains(&memo_before), "cold memos stay warm up to COLD_MAX_ENTRIES within COLD_GRACE_COMMITS before trim: {memo_before}");
    rt.core_mut().images.clear_page_uploads(0);

    rt.core_mut().trim_unused();

    assert!(!rt.core().commit.dirty, "trim_unused must not mark the view dirty");
    assert_eq!(rt.stats.commits, commits_before, "trim_unused must not trigger a commit");
    assert_eq!(rt.core().commit.memo_len(), memo_before, "trim_unused preserves in-grace cold memos");
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    assert!(
        rt.core().text.cached_layout_count() >= 400,
        "desktop active trim keeps recent inactive-tab text layouts warm within STALE_BYTES: {}",
        rt.core().text.cached_layout_count(),
    );
    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    assert!(rt.core().text.cached_layout_count() <= 4, "stale text layouts dropped: {}", rt.core().text.cached_layout_count());
    assert!(rt.core().tree.path_ids.len() < 32, "exited paths pruned: {}", rt.core().tree.path_ids.len());
    assert_eq!(rt.core().images.pages.len(), 1, "only pinned image's page stays live");
    assert!(page0_height >= crate::pixels::IMAGE_PAGE_START_ROWS * 4);
    assert_eq!(
        rt.core().images.pages[0].height,
        crate::pixels::IMAGE_PAGE_START_ROWS,
        "active trim shrinks 4x oversized shelf page back to its used row bucket",
    );
    assert!(rt.core().images.has_slot(&pinned_check, 0), "shown image slot stays pinned");
    assert!(!rt.core().images.has_slot(&stale_check, 0), "unshown image slots evicted");
    assert_eq!(
        rt.core().images.pages[0].dirty,
        Some((0, crate::pixels::IMAGE_PAGE_START_ROWS)),
        "shrunk shelf page marks compacted rows for re-upload",
    );
    assert_eq!(rt.core().images.cpu_bytes(), 0, "Backing::Gpu retains zero CPU page bytes");

    // Continuous 120 Hz loop animation continues smoothly with no rebuild or stall.
    assert!(rt.frame(1.0 / 120.0), "spinner loop still animating after trim_unused");
    assert_eq!(rt.stats.commits, commits_before, "next animated frame needs no rebuild");
}

#[test]
fn rest_shrinks_auxiliary_tree_scroll_edit_and_event_buffers() {
    let mut rt = Runtime::new(State { large: false, tick: 0 }, view, (800.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.tree.versioned_shape_nodes.reserve(512);
    rt.scroll.fold_sections.reserve(512);
    rt.edit.input_scroll.reserve(512);
    rt.events.reserve(512);

    rt.rest();

    assert!(rt.tree.versioned_shape_nodes.capacity() <= 32);
    assert!(rt.scroll.fold_sections.capacity() < 128);
    assert!(rt.edit.input_scroll.capacity() < 128);
    assert!(rt.events.capacity() <= 64);
}

#[test]
fn companion_store_isolates_rests_drops_and_gates_thread_rest_hooks() {
    use std::cell::{Cell, RefCell};
    use std::rc::{Rc, Weak};

    #[derive(Default)]
    struct ProbeSlot {
        tag: u64,
        last_rest_gen: Option<u64>,
        rest_count: usize,
    }

    fn rest_probe(slot: &mut ProbeSlot, commit_gen: u64) {
        slot.last_rest_gen = Some(commit_gen);
        slot.rest_count += 1;
    }

    thread_local! {
        static SHARED_RESTS: Cell<usize> = const { Cell::new(0) };
    }
    fn shared_rest_hook() {
        SHARED_RESTS.set(SHARED_RESTS.get() + 1);
    }

    type Captured = Option<(Weak<RefCell<ProbeSlot>>, u64, u64)>;

    struct ProbeState {
        tag: u64,
        out: Rc<RefCell<Captured>>,
    }

    fn probe_view(s: &ProbeState, _: &mut Cx<ProbeState>) -> El {
        let rc = crate::runtime_slot(ProbeSlot::default, Some(rest_probe));
        rc.borrow_mut().tag = s.tag;
        *s.out.borrow_mut() = Some((
            Rc::downgrade(&rc),
            crate::runtime_commit_generation(),
            crate::commit_generation(),
        ));
        el()
    }

    std::thread::spawn(|| {
        crate::register_thread_rest_hook(shared_rest_hook);
        SHARED_RESTS.set(0);

        let cap_a: Rc<RefCell<Captured>> = Rc::new(RefCell::new(None));
        let cap_b: Rc<RefCell<Captured>> = Rc::new(RefCell::new(None));

        let mut rt_a = Runtime::new(
            ProbeState { tag: 1, out: Rc::clone(&cap_a) },
            probe_view,
            (100.0, 100.0),
            Env::new(true, 1.0),
        );
        let mut rt_b = Runtime::new(
            ProbeState { tag: 2, out: Rc::clone(&cap_b) },
            probe_view,
            (100.0, 100.0),
            Env::new(true, 1.0),
        );

        rt_a.frame(0.0);
        let (weak_a, rt_gen_a1, global_a1) = cap_a.borrow().clone().unwrap();
        assert_eq!(rt_gen_a1, 1);

        rt_b.frame(0.0);
        let (weak_b, rt_gen_b1, global_b1) = cap_b.borrow().clone().unwrap();
        assert_eq!(rt_gen_b1, 1);
        assert_ne!(global_a1, global_b1);
        assert!(!Rc::ptr_eq(&weak_a.upgrade().unwrap(), &weak_b.upgrade().unwrap()));
        assert_eq!(weak_a.upgrade().unwrap().borrow().tag, 1);
        assert_eq!(weak_b.upgrade().unwrap().borrow().tag, 2);

        // Advance rt_b a second time; rt_b's per-runtime gen is 2 while rt_a stays at 1.
        rt_b.update(|s, _| s.tag = 22);
        rt_b.frame(0.0);
        let (_, rt_gen_b2, global_b2) = cap_b.borrow().clone().unwrap();
        assert_eq!(rt_gen_b2, 2);

        // Resting rt_b while rt_a is still active rests ONLY rt_b's slot, not rt_a or shared hooks.
        rt_b.rest();
        assert_eq!(weak_b.upgrade().unwrap().borrow().rest_count, 1);
        assert_eq!(weak_b.upgrade().unwrap().borrow().last_rest_gen, Some(2));
        assert_eq!(weak_a.upgrade().unwrap().borrow().rest_count, 0);
        assert_eq!(
            SHARED_RESTS.get(),
            0,
            "resting window B must not fire thread-shared rest hooks while window A is active"
        );

        // Resting rt_a now puts all live runtimes at rest: rt_a's slot and shared hooks both run.
        rt_a.rest();
        assert_eq!(weak_a.upgrade().unwrap().borrow().rest_count, 1);
        assert_eq!(weak_a.upgrade().unwrap().borrow().last_rest_gen, Some(1));
        assert_eq!(SHARED_RESTS.get(), 1, "shared rest hooks fire once every live runtime rests");

        // Both live runtimes' latest commits stay live; rt_b's superseded first commit is stale.
        assert!(crate::is_live_commit(global_a1));
        assert!(crate::is_live_commit(global_b2));
        assert!(!crate::is_live_commit(global_b1));

        // Dropping rt_a immediately releases its companion slot and removes its commit stamp.
        drop(rt_a);
        assert!(weak_a.upgrade().is_none(), "companion slot must drop with its Runtime");
        assert!(weak_b.upgrade().is_some(), "sibling companion slot stays live");
        assert!(!crate::is_live_commit(global_a1));
        assert!(crate::is_live_commit(global_b2));

        // Re-committing and resting rt_b alone fires shared rest hooks cleanly.
        rt_b.update(|s, _| s.tag = 23);
        rt_b.frame(0.0);
        rt_b.rest();
        assert_eq!(SHARED_RESTS.get(), 2);

        drop(rt_b);
        assert!(weak_b.upgrade().is_none());
    })
    .join()
    .unwrap();
}

#[test]
fn runtime_rest_evicts_offscreen_text_quads_and_keeps_visible_text_warm() {
    use crate::{Color, ScrollSpec, TextStyle};

    const LINE: &str = "Amber lantern orchard quiet harbor, copper meadow signal drift. ";
    fn scrolled_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(320.0, 160.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..30).map(|i| {
                text(format!("{i}. {}", LINE.repeat(3)))
                    .key(format!("p{i}"))
                    .font(TextStyle::new(13.0, 400.0))
                    .color(Color::WHITE)
                    .w_full()
            }))
    }

    let mut rt = Runtime::new((), scrolled_view, (320.0, 160.0), Env::new(true, 2.0));
    #[cfg(debug_assertions)]
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);

    // Scroll far enough down that early paragraphs are mounted but scrolled off-screen.
    for _ in 0..16 {
        rt.wheel(160.0, 80.0, -8.0);
        rt.frame(1.0 / 60.0);
    }
    for _ in 0..40 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }

    let quads_before = rt.paint.text_quads.len();
    let bytes_before = rt.paint.text_quads.bytes();
    assert!(quads_before >= 10, "expected top + scrolled paragraphs cached, got {quads_before}");

    // Active soft trim_unused() keeps off-screen mounted text quads warm while scrolling.
    rt.core_mut().trim_unused();
    assert_eq!(rt.paint.text_quads.len(), quads_before);

    let before_inst: Vec<u8> = bytemuck::cast_slice(&rt.instances).to_vec();

    // Idle rest() evicts off-screen mounted TextQuads entries while keeping visible ones warm.
    rt.rest();
    let quads_after = rt.paint.text_quads.len();
    assert!(quads_after > 0, "visible on-screen text quads must stay warm across rest()");
    assert!(
        quads_after < quads_before,
        "off-screen mounted text quads must evict at rest(): before={quads_before}, after={quads_after}"
    );
    assert!(rt.paint.text_quads.bytes() < bytes_before);
    assert!(rt.paint.text_quads.bytes() <= super::paint::quads::IDLE_TEXT_QUAD_BYTES);

    // Waking renders bit-for-bit identical instances with zero PaintKeep mismatches.
    rt.frame(1.0 / 60.0);
    let after_inst: Vec<u8> = bytemuck::cast_slice(&rt.instances).to_vec();
    assert_eq!(after_inst, before_inst, "visible frame renders identically after rest()");
}

#[test]
fn runtime_rest_preserves_visible_glyph_cache_after_paint_keep_and_text_quads_frames() {
    use crate::{Color, ScrollSpec, TextStyle};

    const LINE: &str = "Amber lantern orchard quiet harbor, copper meadow signal drift. ";
    struct S {
        badge: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let dot_bg = if s.badge { Color::WHITE } else { Color::BLACK };
        col()
            .key("root")
            .size(320.0, 200.0)
            .child(el().key("badge").size(12.0, 12.0).fill(dot_bg))
            .child(
                col()
                    .key("scroll")
                    .size(320.0, 180.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .children((0..30).map(|i| {
                        text(format!("{i}. {}", LINE.repeat(3)))
                            .key(format!("p{i}"))
                            .font(TextStyle::new(13.0, 400.0))
                            .color(Color::WHITE)
                            .w_full()
                    })),
            )
    }

    let mut rt = Runtime::new(S { badge: false }, view, (320.0, 200.0), Env::new(true, 2.0));
    #[cfg(debug_assertions)]
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);

    // Scroll down so early paragraphs stay mounted off-screen while later paragraphs are visible.
    for _ in 0..16 {
        rt.wheel(160.0, 100.0, -8.0);
        rt.frame(1.0 / 60.0);
    }
    for _ in 0..40 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }

    // Trigger an unrelated visual change so glyph_cache.frame advances while every visible
    // paragraph is served from PaintKeep / TextQuads without calling GlyphCache.
    let flat_before_tick = rt.text.glyph_cache.flattened;
    rt.update(|s, tx| { s.badge = true; tx.instant(); });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.text.glyph_cache.flattened, flat_before_tick,
        "unrelated repaint must not re-flatten visible paragraphs"
    );

    let glyph_before = rt.text.glyph_cache.len();
    let glyph_bytes_before = rt.text.glyph_cache.bytes();
    assert!(glyph_before >= 10, "expected off-screen + visible GlyphCache entries, got {glyph_before}");

    let before_inst: Vec<u8> = bytemuck::cast_slice(&rt.instances).to_vec();
    let visible_layout = rt
        .tree
        .nodes
        .iter()
        .enumerate()
        .find_map(|(i, n)| {
            rt.paint.was_seen(i, false)
                .then(|| n.text_layout().and_then(crate::text::TextLayout::single).cloned())
                .flatten()
        })
        .expect("at least one visible single-layout text node");

    // Idle rest() keeps visible layouts warm in GlyphCache while evicting off-screen layouts.
    rt.rest();
    let glyph_after = rt.text.glyph_cache.len();
    assert!(glyph_after > 0, "visible GlyphCache entries must stay warm after PaintKeep/TextQuads frames");
    assert!(
        glyph_after < glyph_before,
        "cold off-screen GlyphCache entries must evict at rest(): before={glyph_before}, after={glyph_after}"
    );
    assert!(rt.text.glyph_cache.bytes() < glyph_bytes_before);

    // Replaying the visible layout directly hits GlyphCache with zero Parley re-flattening.
    let flat_after_rest = rt.text.glyph_cache.flattened;
    let mut replay_out = Vec::new();
    rt.text.set_glyph_inks(Color::WHITE, &[]);
    rt.text.glyphs_in_band_cached(
        &visible_layout,
        [0.0, 0.0],
        1.0,
        false,
        f32::NEG_INFINITY..f32::INFINITY,
        &mut replay_out,
    );
    assert_eq!(
        rt.text.glyph_cache.flattened, flat_after_rest,
        "visible layout must stay warm in GlyphCache across rest()"
    );

    // Waking renders bit-for-bit identical instances with zero PaintKeep mismatches.
    rt.frame(1.0 / 60.0);
    let after_inst: Vec<u8> = bytemuck::cast_slice(&rt.instances).to_vec();
    assert_eq!(after_inst, before_inst, "visible frame renders identically after rest()");
}

#[test]
fn release_hidden_frees_atlas_text_layout_and_paint_caches_and_rebuilds_cleanly() {
    let mut rt = Runtime::new(
        State { large: false, tick: 1 },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    #[cfg(debug_assertions)]
    rt.set_paint_keep_strict(true);
    rt.host.set_fit_height(true);
    rt.frame(0.0);

    assert!(!rt.text.atlas.data.is_empty(), "initial frame rasterizes glyph atlas");
    assert!(rt.text.cached_layout_count() > 0, "initial frame populates text layout cache");
    assert!(rt.commit.layout.live_count() > 0, "initial frame populates layout store");
    assert!(!rt.instances.is_empty(), "initial frame emits paint instances");
    assert!(rt.tree.built);
    let prev_epoch = rt.text.text_epoch();
    let prev_node_ids: Vec<_> = rt.tree.nodes.iter().map(|n| n.id).collect();

    rt.core_mut().release_hidden();

    assert_eq!(rt.text.atlas.data.capacity(), 0, "CPU atlas page 0 backing freed");
    assert_eq!(rt.text.atlas.pages.capacity(), 0, "CPU atlas overflow pages freed");
    assert_eq!(rt.text.cached_layout_count(), 0, "shaped layouts cleared");
    assert_eq!(rt.text.cached_elision_count(), 0, "elision cache cleared");
    assert!(rt.text.glyph_cache.is_empty(), "glyph run cache freed");
    assert_ne!(rt.text.text_epoch(), prev_epoch, "shaped epoch bumped for clean rebuild");
    assert!(rt.tree.nodes.iter().all(|n| n.text_layout().is_none()), "node-held Rc<TextLayout> dropped");
    assert_eq!(rt.tree.nodes.iter().map(|n| n.id).collect::<Vec<_>>(), prev_node_ids, "node IDs preserved");
    assert_eq!(rt.tree.spare_nodes.capacity(), 0, "spare_nodes freed");
    assert_eq!(rt.commit.layout.live_count(), 0, "layout store cleared");
    assert_eq!(rt.commit.layout.storage_stats().slot_capacity, 0, "layout store capacity freed");
    assert_eq!(rt.instances.capacity(), 0, "instances buffer freed");
    assert_eq!(rt.marks.capacity(), 0, "marks buffer freed");
    assert_eq!(rt.paint.inh_scratch.capacity(), 0, "paint inh_scratch freed");
    assert_eq!(rt.paint.drawn.capacity(), 0, "paint drawn buffer freed");
    assert_eq!(rt.paint.keep.retained_bytes(), 0, "PaintKeep swap arenas freed");
    assert!(!rt.tree.built);
    assert!(rt.commit.dirty, "marked dirty for build_for_show / reopen");

    // Background polling while hidden still runs without rebuilding caches prematurely.
    rt.poll = Some(|s: &mut State, _, _| {
        s.tick += 1;
        true
    });
    assert!(rt.poll_hidden());
    assert_eq!(rt.state.tick, 2);
    assert_eq!(rt.text.atlas.data.capacity(), 0, "hidden poll keeps CPU atlas released");
    assert_eq!(rt.commit.layout.live_count(), 0, "hidden poll keeps layout store released");
    rt.poll = None;

    // Reopening via build_for_show and a subsequent frame recovers cleanly.
    assert!(rt.build_for_show(), "released hidden window rebuilds on build_for_show");
    assert!(!rt.instances.is_empty());
    assert!(rt.commit.layout.live_count() > 0);
    assert!(rt.text.cached_layout_count() > 0);
    assert!(!rt.text.atlas.data.is_empty());

    let before_reopen_inst: Vec<u8> = bytemuck::cast_slice(&rt.instances).to_vec();
    rt.frame(1.0 / 60.0);
    assert_eq!(bytemuck::cast_slice::<_, u8>(&rt.instances), before_reopen_inst.as_slice());
    assert_eq!(rt.paint.keep_check_mismatches(), 0);
}

#[test]
fn release_hidden_triggers_reload_for_released_gpu_only_pixels() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use crate::pixels::{Backing, Pixels};

    let px = Pixels::from_rgba_gpu_only(32, 16, [40, 120, 220, 255].repeat(32 * 16));
    let reloads = Arc::new(AtomicUsize::new(0));
    let reloads_cb = Arc::clone(&reloads);
    px.on_reload(move |_| {
        reloads_cb.fetch_add(1, Ordering::SeqCst);
    });
    let mut rt = Runtime::new(
        px.clone(),
        |p: &Pixels, _: &mut Cx<Pixels>| el().size(32.0, 16.0).pixels(p),
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.core_mut().images.set_backing(Backing::Gpu);
    rt.frame(0.0);
    for idx in 0..rt.core().images.pages.len() {
        rt.core_mut().images.drain_page_uploads(idx, false, |_, _, _, _, _| {});
    }
    assert!(px.with_rgba(|_, _, _| ()).is_none(), "GPU upload drops CPU bytes");
    assert!(!px.needs_reload());
    assert_eq!(reloads.load(Ordering::SeqCst), 0);

    rt.core_mut().release_hidden();

    assert!(px.needs_reload(), "release_hidden must latch reload for released GPU-only Pixels");
    assert_eq!(reloads.load(Ordering::SeqCst), 1, "on_reload must fire once on release_hidden");
}
