use super::*;

fn export_at(rt: &mut Runtime<()>, w: f32, h: f32) -> Vec<ExportNode> {
    rt.set_viewport((w, h), 2.0);
    rt.frame(0.0);
    rt.frame(0.0);
    rt.export_nodes()
}

#[test]
fn window_root_emits_viewport_height_while_fit_content_and_page_mode_omit_it() {
    fn full_shell(_: &(), _: &mut Cx<()>) -> El {
        crate::row()
            .key("root")
            .w_full()
            .h_full()
            .child(crate::col().key("body").grow(1.0).h_full().child(crate::text("Shell")))
    }

    let mut rt = Runtime::new((), full_shell, (960.0, 720.0), Env::default());
    let nodes = export_at(&mut rt, 960.0, 720.0);
    let root = &nodes[0];
    assert!(root.decls.contains(&("width", "100%".into())), "{:?}", root.decls);
    assert!(root.decls.contains(&("height", "720px".into())), "{:?}", root.decls);
    let body_node = nodes.iter().find(|n| n.path.ends_with("body")).expect("body");
    assert!(body_node.decls.contains(&("height", "100%".into())), "{:?}", body_node.decls);
    let (_, css) = page(&[(960.0, nodes)]);
    assert!(css.contains("height:720px"), "window root height missing from CSS: {css}");

    // `fit_content_height` leaves root height unset so the page grows with its content.
    let mut fit_rt = Runtime::new((), full_shell, (960.0, 720.0), Env::default());
    fit_rt.host.set_fit_height(true);
    let fit_nodes = export_at(&mut fit_rt, 960.0, 720.0);
    assert!(fit_nodes[0].decls.contains(&("width", "100%".into())), "{:?}", fit_nodes[0].decls);
    assert!(
        !fit_nodes[0].decls.iter().any(|(k, _)| *k == "height"),
        "fit_content_height root must not lock height: {:?}",
        fit_nodes[0].decls,
    );

    // `page_mode` (`web_document`) also leaves root height unset.
    let mut page_rt = Runtime::new((), full_shell, (960.0, 720.0), Env::default());
    page_rt.page_mode();
    let page_nodes = export_at(&mut page_rt, 960.0, 720.0);
    assert!(
        !page_nodes[0].decls.iter().any(|(k, _)| *k == "height"),
        "page_mode root must not lock height: {:?}",
        page_nodes[0].decls,
    );

    // Auto-height window root still resolves to viewport height so `h_full` children do not collapse.
    fn auto_root(_: &(), _: &mut Cx<()>) -> El {
        crate::row()
            .key("root")
            .w_full()
            .child(crate::col().key("fill").grow(1.0).h_full().child(crate::text("Auto")))
    }
    let mut auto_rt = Runtime::new((), auto_root, (960.0, 640.0), Env::default());
    let auto_nodes = export_at(&mut auto_rt, 960.0, 640.0);
    assert!(auto_nodes[0].decls.contains(&("height", "640px".into())), "{:?}", auto_nodes[0].decls);

    // Explicit fractional, bounded, and `h_fit` window roots resolve cleanly.
    fn frac_root(_: &(), _: &mut Cx<()>) -> El {
        crate::col().key("root").w_full().h_frac(0.5).min_h(200.0).max_h(500.0)
    }
    let mut frac_rt = Runtime::new((), frac_root, (960.0, 720.0), Env::default());
    let frac_nodes = export_at(&mut frac_rt, 960.0, 720.0);
    assert!(frac_nodes[0].decls.contains(&("height", "360px".into())), "{:?}", frac_nodes[0].decls);
    assert!(frac_nodes[0].decls.contains(&("min-height", "200px".into())), "{:?}", frac_nodes[0].decls);
    assert!(frac_nodes[0].decls.contains(&("max-height", "500px".into())), "{:?}", frac_nodes[0].decls);

    fn fit_kw_root(_: &(), _: &mut Cx<()>) -> El {
        crate::col().key("root").w_full().h_fit().child(crate::text("Intrinsic"))
    }
    let mut kw_rt = Runtime::new((), fit_kw_root, (960.0, 720.0), Env::default());
    let kw_nodes = export_at(&mut kw_rt, 960.0, 720.0);
    assert!(kw_nodes[0].decls.contains(&("height", "fit-content".into())), "{:?}", kw_nodes[0].decls);
}

#[test]
fn inert_layout_spacers_are_preserved_in_flex_and_grid_while_non_spacers_stay_omitted() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        crate::row()
            .key("root")
            .w_full()
            .h_full()
            .child(crate::el().key("sidebar-slot").w(240.0).h_full().inert())
            .child(
                crate::col()
                    .key("panel")
                    .grow(1.0)
                    .h_full()
                    .child(crate::text("Main content").key("main-title"))
                    .child(
                        crate::row()
                            .key("toolbar")
                            .w_full()
                            .h(32.0)
                            .child(crate::text("Left").key("left"))
                            .child(crate::el().key("flex-gap").grow(1.0).inert())
                            .child(crate::text("Right").key("right")),
                    )
                    .child(
                        crate::row()
                            .key("nested-slot")
                            .inert()
                            .child(crate::el().key("nested-inner").w(48.0).h(24.0)),
                    )
                    .child(
                        crate::el()
                            .key("grid-box")
                            .w(240.0)
                            .h(40.0)
                            .equal_columns(2)
                            .child(crate::el().key("grid-spacer").grid_cell(0).w(80.0).h(40.0).inert())
                            .child(crate::text("Cell").key("grid-cell").grid_cell(1)),
                    ),
            )
            // Zero-size, out-of-flow, semantic/content, secure, hidden, and invisible inert nodes stay omitted.
            .child(crate::el().key("zero-inert").w(0.0).h(0.0).inert())
            .child(crate::el().key("abs-inert").absolute(0.0, 0.0).w(240.0).h_full().inert())
            .child(
                crate::col()
                    .key("inert-content")
                    .w(120.0)
                    .h(40.0)
                    .inert()
                    .child(crate::text("Inert text").key("inert-txt"))
                    .child(
                        crate::row()
                            .key("inert-btn")
                            .role("button")
                            .label("Inert btn")
                            .href("https://example.com/nope")
                            .size(80.0, 24.0),
                    ),
            )
            .child(crate::el().key("inert-sec").w(100.0).h(20.0).inert().secure())
            .child(crate::el().key("hidden-inert").w(100.0).h(20.0).hidden(true).inert())
            .child(crate::el().key("zero-opacity-inert").w(100.0).h(20.0).opacity(0.0).inert())
    }

    let mut rt = Runtime::new((), view, (960.0, 720.0), Env::default());
    let nodes = export_at(&mut rt, 960.0, 720.0);
    let pos = |k: &str| {
        nodes
            .iter()
            .position(|n| n.path.ends_with(k))
            .unwrap_or_else(|| panic!("missing exported node {k}: {nodes:?}"))
    };

    let slot_idx = pos("sidebar-slot");
    let panel_idx = pos("panel");
    assert!(slot_idx < panel_idx, "sidebar-slot must precede panel in document order");

    let slot = &nodes[slot_idx];
    assert_eq!(
        (slot.tag, slot.attrs.as_str(), slot.inner.as_str(), slot.text),
        ("div", " aria-hidden=\"true\"", "", false),
    );
    assert!(slot.decls.contains(&("width", "240px".into())), "{:?}", slot.decls);
    assert!(slot.decls.contains(&("height", "100%".into())), "{:?}", slot.decls);
    assert!(slot.decls.contains(&("pointer-events", "none".into())), "{:?}", slot.decls);

    let gap_idx = pos("flex-gap");
    assert!(pos("left") < gap_idx && gap_idx < pos("right"));
    assert!(nodes[gap_idx].decls.contains(&("flex-grow", "1".into())), "{:?}", nodes[gap_idx].decls);
    assert!(nodes[gap_idx].decls.contains(&("pointer-events", "none".into())));

    let nested_slot = pos("nested-slot");
    let nested_inner = pos("nested-inner");
    assert_eq!(nested_inner, nested_slot + 1);
    assert!(nodes[nested_inner].decls.contains(&("width", "48px".into())));
    assert!(nodes[nested_inner].decls.contains(&("height", "24px".into())));

    let grid_spacer = &nodes[pos("grid-spacer")];
    assert!(pos("grid-spacer") < pos("grid-cell"));
    assert!(grid_spacer.decls.contains(&("grid-column", "1 / span 1".into())), "{:?}", grid_spacer.decls);
    assert!(grid_spacer.decls.contains(&("grid-row", "1 / span 1".into())), "{:?}", grid_spacer.decls);
    assert!(grid_spacer.decls.contains(&("width", "80px".into())), "{:?}", grid_spacer.decls);

    for omitted in [
        "zero-inert",
        "abs-inert",
        "inert-content",
        "inert-txt",
        "inert-btn",
        "inert-sec",
        "hidden-inert",
        "zero-opacity-inert",
    ] {
        assert!(!nodes.iter().any(|n| n.path.ends_with(omitted)), "{omitted} must stay omitted");
    }

    let (body, css) = page(&[(960.0, nodes)]);
    for leaked in ["Inert text", "Inert btn", "https://example.com/nope"] {
        assert!(!body.contains(leaked) && !css.contains(leaked), "leaked {leaked}: {body}");
    }
    let opened = body.matches('<').count() - body.matches("</").count();
    assert_eq!(opened, body.matches("</").count(), "every element closes: {body}");
}

#[test]
fn inert_spacer_behind_scoped_modal_stays_omitted_while_live_spacers_remain() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        crate::row()
            .key("root")
            .w_full()
            .h_full()
            .child(crate::el().key("outside-slot").w(120.0).h_full().inert())
            .child(
                crate::col()
                    .key("blocked-pane")
                    .grow(1.0)
                    .h_full()
                    .child(crate::el().key("blocked-slot").w(80.0).h(40.0).inert())
                    .child(crate::text("Behind modal").key("behind")),
            )
            .child(
                crate::row()
                    .key("dlg")
                    .role("dialog")
                    .label("Scoped")
                    .w(240.0)
                    .h(120.0)
                    .modal(true, |_: &mut ()| {})
                    .modal_scope("blocked-pane")
                    .child(crate::el().key("dlg-slot").w(16.0).h_full().inert())
                    .child(crate::text("Modal body").key("dlg-txt")),
            )
    }

    let mut rt = Runtime::new((), view, (800.0, 600.0), Env::default());
    let nodes = export_at(&mut rt, 800.0, 600.0);
    assert!(nodes.iter().any(|n| n.path.ends_with("outside-slot")), "unblocked spacer remains");
    assert!(nodes.iter().any(|n| n.path.ends_with("dlg-slot")), "spacer inside modal remains");
    assert!(!nodes.iter().any(|n| n.path.ends_with("blocked-slot")), "spacer behind modal must stay omitted");
    assert!(!nodes.iter().any(|n| n.path.ends_with("behind")), "content behind modal must stay omitted");
}

#[test]
fn responsive_widths_merge_inert_spacer_and_keep_window_height_in_base_css() {
    fn shell(_: &(), cx: &mut Cx<()>) -> El {
        let sidebar_w = if cx.window_size().0 >= 1200.0 { 260.0 } else { 200.0 };
        crate::row()
            .key("root")
            .w_full()
            .h_full()
            .child(crate::el().key("sidebar-slot").w(sidebar_w).h_full().inert())
            .child(crate::col().key("panel").grow(1.0).h_full().child(crate::text("Workspace")))
    }

    let mut rt = Runtime::new((), shell, (960.0, 720.0), Env::default());
    let narrow = export_at(&mut rt, 960.0, 720.0);
    let wide = export_at(&mut rt, 1280.0, 720.0);
    let (body, css) = page(&[(960.0, narrow), (1280.0, wide)]);
    let (base, media) = css.split_once("@media (min-width:1280px){").expect("wide media query");

    assert_eq!(body.matches("aria-hidden=\"true\"").count(), 1, "merged body has one spacer: {body}");
    assert!(base.contains("height:720px"), "window root height in base CSS: {base}");
    assert!(base.contains("width:200px"), "narrow spacer width in base CSS: {base}");
    assert!(base.contains("pointer-events:none"), "inert spacer pointer-events in base CSS: {base}");
    assert!(media.contains("width:260px"), "wide spacer width in media CSS: {media}");
    assert!(!media.contains("height:720px"), "unchanged root height not repeated in media CSS: {media}");
}