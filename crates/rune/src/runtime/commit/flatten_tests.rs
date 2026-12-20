use super::*;
use crate::{Align, Color, Direction, Env, GrowthSpec, Pixels, Side, TextEdit, TextStyle, col, el, memo, row, text, text_input};

fn sample_pixels() -> Pixels {
    let px = Pixels::new();
    px.set(4, 2, vec![255; 4 * 2 * 4]);
    px
}

fn sample_tree(edit: &TextEdit, px: &Pixels) -> El {
    let hover = Anim::from(Spring::new(0.2, 0.0));
    col().key("root").size(320.0, 240.0)
        .trace_namespace("test", "flatten")
        .hover_motion_within(hover, hover)
        .child(
            col().key("stack").w_full().growth(GrowthSpec::default())
                .child(el().key("row-snap").w_full().h(20.0).child(text("snap")))
                .child(
                    el().key("row-anim").w_full().animate_layout()
                        .child(text("anim"))
                        .child(el().key("pop").size(30.0, 12.0).anchored("row-snap", Side::Left, Align::Start, 4.0)),
                ),
        )
        .child(
            row().key("rtl").dir(Direction::Rtl).instant_changes().scale(1.25).time_scale(0.5)
                .border(1.0, Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 }).border_layout().corners([2.0, 4.0, 6.0, 8.0])
                .child(el().key("anchor-target").size(40.0, 20.0).animated_changes().matched("m1").help("tip"))
                .child(el().key("rtl-pop").size(24.0, 12.0).anchored("anchor-target", Side::Left, Align::Start, 6.0))
                .child(el().key("inert-box").inert().child(text("muted"))),
        )
        .child(el().key("pic-styled").w(40.0).max_w(30.0).pixels(px))
        .child(el().key("pic-measured").w_full().max_w(80.0).pixels(px))
        .child(el().key("fit").w(100.0).h(80.0).aspect_fit(2.0))
        .child(el().key("sx-one").w(120.0).h(30.0).scroll_x().child(el().key("only").w_full().h(20.0)))
        .child(
            el().key("sx-many").w(120.0).h(30.0).scroll_x()
                .child(el().key("a").w_full().h(20.0))
                .child(el().key("b").w(50.0).h(20.0)),
        )
        .child(text_input(edit, TextStyle::new(14.0, 400.0)).key("field").w(100.0).h(24.0))
}

fn run_flatten<E: FlattenEl>(el: E, foreground: Option<Color>) -> (Vec<Node>, types::NodeTables, LayoutEngine) {
    let mut taffy = LayoutEngine::with_capacity(32);
    taffy.begin_commit();
    let mut nodes = Vec::new();
    let mut tables = types::NodeTables::default();
    let mut path_buf = String::new();
    let mut old_nodes = Vec::new();
    let old_index = NodeIndex::default();
    let committed = HashMap::default();
    let mut path_ids = HashMap::default();
    let mut next_id = 1u64;
    let mut memo_ctx = memo_reuse::MemoFlattenCtx {
        old_nodes: &mut old_nodes,
        old_present_len: 0,
        old_node_index: &old_index,
        old_cursor: 0,
        committing: true,
        committed: &committed,
        committed_lists: &committed,
        committed_siblings: None,
        parked: None,
        retained: None,
        pending: Vec::new(),
        reused: Vec::new(),
        path_ids: &mut path_ids,
        next_id: &mut next_id,
        tables: &mut tables,
        prev_overrides: None,
        hidden_boxes: &[],
        foreground,
        live_clock: None,
        lands: false,
        missed_virtual_memo: false,
        frozen_texts: None,
        frozen_applied: 0,
    };
    let at = Place { parent: None, index: 0, motion: crate::tok::motion::DEFAULT, in_row: RowLayout::Free, parent_row: true, parent_sx: None };
    let _ = flatten_node(el, at, &mut FlattenTarget { path_buf: &mut path_buf, taffy: &mut taffy, nodes: &mut nodes, scale: 2.0, memo_ctx: &mut memo_ctx });
    taffy.finish_flatten();
    (nodes, tables, taffy)
}

fn assert_nodes_match(
    owned: &[Node],
    tables_owned: &types::NodeTables,
    borrowed: &[Node],
    tables_borrowed: &types::NodeTables,
    taffy_owned: Option<&LayoutEngine>,
    taffy_borrowed: Option<&LayoutEngine>,
) {
    assert_eq!(owned.len(), borrowed.len(), "node count");
    for (i, (a, b)) in owned.iter().zip(borrowed.iter()).enumerate() {
        assert_eq!(a.id, b.id, "node {i} id");
        assert_eq!(a.path, b.path, "node {i} path");
        assert_eq!(a.key, b.key, "node {i} key");
        assert_eq!(a.role(), b.role(), "node {i} role");
        assert_eq!(a.parent(), b.parent(), "node {i} parent");
        assert_eq!(a.text().map(|t| (&t.content, t.color, t.dir(), t.shape())), b.text().map(|t| (&t.content, t.color, t.dir(), t.shape())), "node {i} text");
        assert_eq!(a.input.as_ref().map(|x| (x.placeholder_color, x.caret, x.selection)), b.input.as_ref().map(|x| (x.placeholder_color, x.caret, x.selection)), "node {i} input");
        assert_eq!(a.vis.radii(), b.vis.radii(), "node {i} radii");
        assert_eq!(a.vis.border_width(), b.vis.border_width(), "node {i} border_width");
        assert_eq!(a.vis_flags, b.vis_flags, "node {i} vis_flags");
        assert_eq!(tables_owned.node_hover_within(a), tables_borrowed.node_hover_within(b), "node {i} hover_within");
        assert_eq!(tables_owned.node_motion(a), tables_borrowed.node_motion(b), "node {i} motion");
        assert_eq!(a.static_scale, b.static_scale, "node {i} static_scale");
        assert_eq!(a.time_scale, b.time_scale, "node {i} time_scale");
        assert_eq!(a.in_row(), b.in_row(), "node {i} in_row");
        assert_eq!(a.width_leads(), b.width_leads(), "node {i} width_leads");
        assert_eq!(a.instant_changes(), b.instant_changes(), "node {i} instant_changes");
        assert_eq!(a.animated_changes(), b.animated_changes(), "node {i} animated_changes");
        assert_eq!(a.streaming(), b.streaming(), "node {i} streaming");
        assert_eq!(a.whole(), b.whole(), "node {i} whole");
        assert_eq!(a.hidden(), b.hidden(), "node {i} hidden");
        assert_eq!(a.inert(), b.inert(), "node {i} inert");
        assert_eq!(a.flow(), b.flow(), "node {i} flow");
        assert_eq!(a.directed(), b.directed(), "node {i} directed");
        assert_eq!(a.pin(), b.pin(), "node {i} pin");
        assert_eq!(a.ime_option_as_alt(), b.ime_option_as_alt(), "node {i} ime_option_as_alt");
        assert_eq!(a.ime_purpose(), b.ime_purpose(), "node {i} ime_purpose");
        assert_eq!(a.cold.is_empty(), b.cold.is_empty(), "node {i} cold empty");
        assert_eq!(a.transition(), b.transition(), "node {i} transition");
        assert_eq!(a.frame_motion(), b.frame_motion(), "node {i} frame_motion");
        assert_eq!(a.opacity_motion(), b.opacity_motion(), "node {i} opacity_motion");
        assert_eq!(a.trace_namespace, b.trace_namespace, "node {i} trace_namespace");
        assert_eq!(a.above.as_ref().map(|x| (&x.key, x.side, x.align, x.gap)), b.above.as_ref().map(|x| (&x.key, x.side, x.align, x.gap)), "node {i} above");
        assert_eq!(a.matched, b.matched, "node {i} matched");
        assert_eq!(a.pixel_aspect, b.pixel_aspect, "node {i} pixel_aspect");
        assert_eq!(a.aspect_fit.as_ref().map(|x| (x.0, &x.1)), b.aspect_fit.as_ref().map(|x| (x.0, &x.1)), "node {i} aspect_fit");
        assert_eq!(a.help, b.help, "node {i} help");
        assert_eq!(a.large_content(), b.large_content(), "node {i} large_content");
        assert_eq!(a.scroll_axes, b.scroll_axes, "node {i} scroll_axes");
        assert_eq!(a.trailing_space_on_double_click, b.trailing_space_on_double_click, "node {i} trailing_space_on_double_click");
        if let (Some(ta), Some(tb)) = (taffy_owned, taffy_borrowed) {
            assert_eq!(ta.style(a.taffy), tb.style(b.taffy), "node {i} style");
        } else {
            assert_eq!(a.geom_flags, b.geom_flags, "node {i} geom_flags");
        }
    }
}

#[test]
fn owned_and_borrowed_flatten_produce_identical_nodes() {
    let edit = TextEdit::new("hello");
    let px = sample_pixels();
    let tree = sample_tree(&edit, &px);
    let fg = Some(Color { r: 0.2, g: 0.4, b: 0.6, a: 1.0 });
    let (borrowed, tables_borrowed, taffy_borrowed) = run_flatten(&tree, fg);
    let (owned, tables_owned, taffy_owned) = run_flatten(tree, fg);
    assert_nodes_match(&owned, &tables_owned, &borrowed, &tables_borrowed, Some(&taffy_owned), Some(&taffy_borrowed));
    // Verify RTL actually mirrored the anchor on both paths.
    let pop = owned.iter().find(|n| n.key.as_deref() == Some("rtl-pop")).unwrap();
    assert_eq!(pop.above.as_ref().unwrap().side, Side::Right);
    assert_eq!(pop.above.as_ref().unwrap().align, Align::Start);
}

#[test]
fn memo_children_and_plain_children_flatten_to_matching_node_tables() {
    struct S {
        edit: TextEdit,
        px: Pixels,
        use_memo: bool,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.foreground(Color { r: 0.2, g: 0.4, b: 0.6, a: 1.0 });
        if s.use_memo {
            let extra = el().key("tail").size(20.0, 10.0).child(text("extra"));
            memo("root", 1u32, || sample_tree(&s.edit, &s.px)).child(extra)
        } else {
            sample_tree(&s.edit, &s.px).child(el().key("tail").size(20.0, 10.0).child(text("extra")))
        }
    }
    let env = Env::new(true, 2.0);
    let mut plain = Runtime::new(S { edit: TextEdit::new("hello"), px: sample_pixels(), use_memo: false }, view, (320.0, 240.0), env);
    let mut memoed = Runtime::new(S { edit: TextEdit::new("hello"), px: sample_pixels(), use_memo: true }, view, (320.0, 240.0), env);
    plain.frame(0.0);
    memoed.frame(0.0);
    assert_nodes_match(&plain.tree.nodes, &plain.tree.tables, &memoed.tree.nodes, &memoed.tree.tables, None, None);
    for i in 0..plain.tree.nodes.len() { assert_eq!(plain.node_target(i), memoed.node_target(i), "node {i} target"); }
    for i in 0..plain.tree.nodes.len() {
        assert_eq!(plain.node_local(i), memoed.node_local(i), "node {i} local");
    }
}

#[test]
fn cold_packing_handles_el_only_cold_meta_only_and_shared_clones() {
    let px = sample_pixels();
    let own_spring = Spring::new(0.15, 0.0);
    let tree = col().key("root").size(200.0, 120.0)
        // Plain node: empty ElCold, no metadata -> empty NodeCold (even when keyed).
        .child(el().key("plain").size(20.0, 20.0))
        // Non-empty ElCold containing only fields that do not live in NodeCold -> still empty NodeCold.
        .child(el().key("el-only").size(20.0, 20.0).motion(own_spring).animated_changes().ime_option_as_alt(true))
        // Common core NodeCold fields pack without allocating NodeRare (both debug & release).
        .child(el().key("cold-packed").size(20.0, 20.0).scale(1.5).time_scale(0.5).focusable(true).label("Core").help("Core tip").transition(crate::Transition::opacity()))
        // Disabled a11y flag stays in core NodeCold without allocating NodeRare.
        .child(el().key("disabled-core").size(20.0, 20.0).disabled(true))
        // Scroll viewport stays in core NodeCold in release; debug builds track scroll_source in NodeRare.
        .child(el().key("scroll-core").size(20.0, 20.0).scroll(crate::ScrollSpec::default()))
        // Empty ElCold with pixel_aspect metadata only -> packs NodeCold from metadata alone.
        .child(el().key("pic-only").w(40.0).pixels(&px))
        // Matched element with its own motion override -> preserves (id, Some(own_spring)).
        .child(el().key("matched-motion").size(20.0, 20.0).motion(own_spring).matched("card").label("Card").help("Open card"));

    let cloned = tree.clone();
    let (borrowed, tables_borrowed, taffy_borrowed) = run_flatten(&tree, None);
    let (owned_shared, tables_shared, taffy_shared) = run_flatten(cloned, None);
    let (owned_unique, tables_unique, taffy_unique) = run_flatten(tree, None);

    assert_nodes_match(&owned_shared, &tables_shared, &borrowed, &tables_borrowed, Some(&taffy_shared), Some(&taffy_borrowed));
    assert_nodes_match(&owned_unique, &tables_unique, &borrowed, &tables_borrowed, Some(&taffy_unique), Some(&taffy_borrowed));

    fn by_key<'a>(nodes: &'a [Node], k: &str) -> &'a Node {
        nodes.iter().find(|n| n.key.as_deref() == Some(k)).unwrap()
    }
    assert!(by_key(&owned_unique, "plain").cold.is_empty());
    assert!(by_key(&owned_unique, "el-only").cold.is_empty());
    assert_eq!(tables_unique.node_motion(by_key(&owned_unique, "el-only")), own_spring);
    assert!(by_key(&owned_unique, "el-only").animated_changes());
    let cold_packed = by_key(&owned_unique, "cold-packed");
    assert!(!cold_packed.cold.is_empty());
    assert!(cold_packed.cold.rare.is_empty(), "common core fields must not allocate NodeRare");
    assert_eq!(cold_packed.static_scale, 1.5);
    assert_eq!(cold_packed.time_scale, 0.5);
    assert!(cold_packed.focus.enabled);
    assert_eq!(cold_packed.label.as_deref(), Some("Core"));
    assert_eq!(cold_packed.help.as_deref(), Some("Core tip"));
    assert_eq!(cold_packed.transition(), Some(crate::Transition::opacity()));
    assert!(cold_packed.cold.transition.is_none(), "preset Transition::opacity must stay inline");
    let disabled_core = by_key(&owned_unique, "disabled-core");
    assert!(!disabled_core.cold.is_empty());
    assert!(disabled_core.cold.rare.is_empty(), "disabled stays in core NodeCold");
    assert!(disabled_core.a11y.disabled);
    let scroll_core = by_key(&owned_unique, "scroll-core");
    assert!(!scroll_core.cold.is_empty());
    assert!(scroll_core.scroll.is_some());
    #[cfg(not(debug_assertions))]
    assert!(scroll_core.cold.rare.is_empty(), "plain scroll stays in core NodeCold in release");
    #[cfg(debug_assertions)]
    assert!(
        scroll_core.cold.rare.get().is_some_and(|r| r.scroll_source.is_some()),
        "debug scroll_source lives in NodeRare"
    );
    assert_eq!(by_key(&owned_unique, "el-only").ime_option_as_alt(), crate::OptionAsAlt::Both);
    assert!(!by_key(&owned_unique, "pic-only").cold.is_empty());
    assert!(!by_key(&owned_unique, "pic-only").cold.rare.is_empty(), "pixel_aspect allocates NodeRare");
    assert_eq!(by_key(&owned_unique, "pic-only").pixel_aspect, Some(2.0));
    let matched = by_key(&owned_unique, "matched-motion");
    assert!(!matched.cold.rare.is_empty(), "matched allocates NodeRare");
    assert_eq!(matched.matched.as_ref().map(|(id, m)| (&**id, *m)), Some(("card", Some(own_spring))));
    assert_eq!(matched.label.as_deref(), Some("Card"));
    assert_eq!(matched.help.as_deref(), Some("Open card"));
}

#[test]
fn option_as_alt_modes_flatten_consistently_and_keep_bool_signature_compatible() {
    struct BoolFlag(bool);
    impl From<BoolFlag> for bool {
        fn from(f: BoolFlag) -> bool { f.0 }
    }
    // Existing `El::ime_option_as_alt(bool)` signature stays concrete, so both function pointers
    // and `.into()` type inference keep compiling unchanged.
    let legacy: fn(El, bool) -> El = El::ime_option_as_alt;
    let tree = col().key("root").size(200.0, 120.0)
        .child(el().key("default").size(10.0, 10.0))
        .child(el().key("none").size(10.0, 10.0).ime_option_as_alt_mode(crate::OptionAsAlt::None))
        .child(el().key("left").size(10.0, 10.0).ime_option_as_alt_mode(crate::OptionAsAlt::Left))
        .child(el().key("right").size(10.0, 10.0).ime_option_as_alt_mode(crate::OptionAsAlt::Right))
        .child(el().key("both").size(10.0, 10.0).ime_option_as_alt_mode(crate::OptionAsAlt::Both))
        .child(el().key("cleared").size(10.0, 10.0).ime_option_as_alt_mode(crate::OptionAsAlt::Left).ime_option_as_alt_mode(crate::OptionAsAlt::None))
        .child(legacy(el().key("legacy-true").size(10.0, 10.0), true))
        .child(el().key("legacy-into").size(10.0, 10.0).ime_option_as_alt(BoolFlag(false).into()));

    let (borrowed, tables_borrowed, taffy_borrowed) = run_flatten(&tree, None);
    let (owned, tables_owned, taffy_owned) = run_flatten(tree, None);
    assert_nodes_match(&owned, &tables_owned, &borrowed, &tables_borrowed, Some(&taffy_owned), Some(&taffy_borrowed));

    let by_key = |k: &str| owned.iter().find(|n| n.key.as_deref() == Some(k)).unwrap();
    assert_eq!(by_key("default").ime_option_as_alt(), crate::OptionAsAlt::None);
    assert_eq!(by_key("none").ime_option_as_alt(), crate::OptionAsAlt::None);
    assert_eq!(by_key("left").ime_option_as_alt(), crate::OptionAsAlt::Left);
    assert_eq!(by_key("right").ime_option_as_alt(), crate::OptionAsAlt::Right);
    assert_eq!(by_key("both").ime_option_as_alt(), crate::OptionAsAlt::Both);
    assert_eq!(by_key("cleared").ime_option_as_alt(), crate::OptionAsAlt::None);
    assert_eq!(by_key("legacy-true").ime_option_as_alt(), crate::OptionAsAlt::Both);
    assert_eq!(by_key("legacy-into").ime_option_as_alt(), crate::OptionAsAlt::None);
    assert_eq!(crate::OptionAsAlt::from(false), crate::OptionAsAlt::None);
    assert_eq!(crate::OptionAsAlt::from(true), crate::OptionAsAlt::Both);
    assert_eq!(crate::OptionAsAlt::default(), crate::OptionAsAlt::None);
}

#[test]
fn ime_purpose_modes_flatten_consistently_and_keep_cold_empty_on_default() {
    let plain = el().key("plain").size(10.0, 10.0).ime_purpose(crate::ImePurpose::Normal);
    assert!(plain.cold.is_empty(), "setting default Normal allocates no ElCold");

    let tree = col().key("root").size(200.0, 120.0)
        .child(el().key("default").size(10.0, 10.0))
        .child(plain)
        .child(el().key("password").size(10.0, 10.0).ime_purpose(crate::ImePurpose::Password))
        .child(el().key("terminal").size(10.0, 10.0).ime_purpose(crate::ImePurpose::Terminal))
        .child(
            el().key("cleared")
                .size(10.0, 10.0)
                .ime_purpose(crate::ImePurpose::Terminal)
                .ime_purpose(crate::ImePurpose::Normal),
        );

    let (borrowed, tables_borrowed, taffy_borrowed) = run_flatten(&tree, None);
    let (owned, tables_owned, taffy_owned) = run_flatten(tree, None);
    assert_nodes_match(&owned, &tables_owned, &borrowed, &tables_borrowed, Some(&taffy_owned), Some(&taffy_borrowed));

    let by_key = |k: &str| owned.iter().find(|n| n.key.as_deref() == Some(k)).unwrap();
    assert_eq!(by_key("default").ime_purpose(), crate::ImePurpose::Normal);
    assert_eq!(by_key("plain").ime_purpose(), crate::ImePurpose::Normal);
    assert_eq!(by_key("password").ime_purpose(), crate::ImePurpose::Password);
    assert_eq!(by_key("terminal").ime_purpose(), crate::ImePurpose::Terminal);
    assert_eq!(by_key("cleared").ime_purpose(), crate::ImePurpose::Normal);
    assert_eq!(crate::ImePurpose::default(), crate::ImePurpose::Normal);
}

#[test]
fn push_usize_formats_single_and_multi_digit_indices() {
    for n in [0usize, 1, 9, 10, 42, 999, 1_234_567, usize::MAX] {
        let mut buf = String::from("root/#");
        push_usize(&mut buf, n);
        assert_eq!(buf, format!("root/#{n}"));
    }
}

#[test]
fn path_segment_encoding_is_injective_and_preserves_unambiguous_paths() {
    use super::path::*;

    // Unambiguous keys stay verbatim.
    for plain in ["root", "ancestor:a", "row:R-94#dup1", "width:50%", "C:\\dir\\file", "#header", "#fff", "#"] {
        assert_eq!(node_path("#0", Some(plain), 0), format!("#0/{plain}"));
        assert_eq!(decode_key_segment(plain).as_deref(), Some(plain));
        assert!(segment_matches_key(plain, plain));
    }

    // Distinct keys and positional indices never collide, and round-trip through decode.
    let tricky = [
        "", "#0", "#12", "#!", "#!foo", "#!a%2Fb", "a/b", "a/b/c",
        "ancestor:a/#0", "ancestor:a%2F#0", "#!ancestor:a%2F#0", "a/b%25c", "café/50%/%2F",
    ];
    let mut encoded = std::collections::HashSet::new();
    for &k in &tricky {
        let p = node_path("#0", Some(k), 0);
        let mut buf = String::from("#0");
        push_segment(&mut buf, Some(k), 0);
        assert_eq!(p, buf, "node_path and push_segment agree for {k:?}");
        let seg = p.strip_prefix("#0/").unwrap();
        assert!(!seg.is_empty() && !seg.contains('/'), "encoded segment {seg:?} for {k:?}");
        assert!(!is_unkeyed_segment(seg), "escaped key {seg:?} must not read as unkeyed");
        assert!(encoded.insert(seg.to_owned()), "collision for {k:?} -> {seg:?}");
        assert_eq!(decode_key_segment(seg).as_deref(), Some(k), "round-trip for {k:?}");
        assert!(segment_matches_key(seg, k));
        assert!(in_scope(&p, Some(k)));
    }
    assert!(encoded.insert("#0".to_owned()), "unkeyed #0 must not collide with any escaped key");
    assert_eq!(decode_key_segment("#0"), None);

    // Child path vs sibling key containing '/'.
    let child_path = node_path(&node_path("#0", Some("ancestor:a"), 0), None, 0);
    let sibling_path = node_path("#0", Some("ancestor:a/#0"), 1);
    assert_eq!(child_path, "#0/ancestor:a/#0");
    assert_ne!(child_path, sibling_path);

    // Keyed suffix matching across unkeyed nodes and escaped '/' keys.
    let row_field = node_path(&node_path("#0/viewport/rows", Some("row/0"), 0), Some("field"), 0);
    assert!(keyed_suffix_matches(&row_field, "row/0/field"));
    assert!(keyed_suffix_matches(&row_field, "rows/row/0/field"));
    assert!(crate::flight::selects("row/0/field", &row_field, Some("field")));
    assert!(!keyed_suffix_matches(&row_field, "viewport/field"));
}

#[test]
fn text_input_color_drives_uninked_caret_placeholder_and_selection() {
    let edit = TextEdit::new("");
    let st = TextStyle::new(14.0, 400.0);
    let ink = Color { r: 0.1, g: 0.15, b: 0.2, a: 1.0 };
    let ink2 = Color { r: 0.2, g: 0.4, b: 0.1, a: 1.0 };
    let fg = Color { r: 0.9, g: 0.9, b: 0.95, a: 1.0 };
    let custom_caret = Color { r: 0.9, g: 0.1, b: 0.3, a: 1.0 };
    let custom_sel = Color { r: 0.1, g: 0.5, b: 0.9, a: 0.3 };
    let custom_ph = Color { r: 0.4, g: 0.4, b: 0.4, a: 1.0 };

    let input_colors = |el: El, foreground: Option<Color>| {
        let (nodes, _, _) = run_flatten(el, foreground);
        let i = nodes[0].input.as_ref().unwrap();
        (nodes[0].text().unwrap().color, i.caret, i.placeholder_color, i.selection)
    };

    // Field with .color(ink) and no Cx::foreground derives caret, placeholder and selection from ink.
    assert_eq!(
        input_colors(text_input(&edit, st).color(ink), None),
        (ink, ink, ink.alpha(0.4), ink.alpha(0.2)),
    );

    // Field's own .color(ink) beats Cx::foreground(fg), matching CSS caret-color: auto.
    assert_eq!(
        input_colors(text_input(&edit, st).color(ink), Some(fg)),
        (ink, ink, ink.alpha(0.4), ink.alpha(0.2)),
    );

    // Uncoloured field still follows Cx::foreground(fg).
    assert_eq!(
        input_colors(text_input(&edit, st), Some(fg)),
        (fg, fg, fg.alpha(0.4), fg.alpha(0.2)),
    );

    // Chaining .color updates uninked defaults to the latest colour.
    assert_eq!(
        input_colors(text_input(&edit, st).color(ink).color(ink2), None),
        (ink2, ink2, ink2.alpha(0.4), ink2.alpha(0.2)),
    );

    // Explicit .caret, .caret_color, .placeholder and .selection_color survive .color regardless of call order.
    assert_eq!(
        input_colors(text_input(&edit, st).caret(custom_caret, custom_sel).color(ink), Some(fg)),
        (ink, custom_caret, ink.alpha(0.4), custom_sel),
    );
    assert_eq!(
        input_colors(text_input(&edit, st).color(ink).caret(custom_caret, custom_sel), Some(fg)),
        (ink, custom_caret, ink.alpha(0.4), custom_sel),
    );
    assert_eq!(
        input_colors(text_input(&edit, st).caret_color(custom_caret).color(ink), Some(fg)),
        (ink, custom_caret, ink.alpha(0.4), ink.alpha(0.2)),
    );
    assert_eq!(
        input_colors(text_input(&edit, st).color(ink).caret_color(custom_caret), Some(fg)),
        (ink, custom_caret, ink.alpha(0.4), ink.alpha(0.2)),
    );
    assert_eq!(
        input_colors(text_input(&edit, st).placeholder("Hint", custom_ph).color(ink), Some(fg)),
        (ink, ink, custom_ph, ink.alpha(0.2)),
    );
    assert_eq!(
        input_colors(text_input(&edit, st).selection_color(custom_sel).color(ink), Some(fg)),
        (ink, ink, ink.alpha(0.4), custom_sel),
    );
    // .caret_color and .selection_color compose independently without clobbering each other or .caret.
    assert_eq!(
        input_colors(text_input(&edit, st).caret_color(custom_caret).selection_color(custom_sel).color(ink), Some(fg)),
        (ink, custom_caret, ink.alpha(0.4), custom_sel),
    );
    assert_eq!(
        input_colors(text_input(&edit, st).selection_color(custom_sel).caret_color(custom_caret).color(ink), Some(fg)),
        (ink, custom_caret, ink.alpha(0.4), custom_sel),
    );
    assert_eq!(
        input_colors(text_input(&edit, st).caret(ink2, custom_sel).caret_color(custom_caret), Some(fg)),
        (fg, custom_caret, fg.alpha(0.4), custom_sel),
    );

    // .caret_color also sets cold.caret on selectable text without touching selection.
    let (nodes, _, _) = run_flatten(
        crate::text("hello").selectable(true).selection_color(custom_sel).caret_color(custom_caret),
        Some(fg),
    );
    let spec = nodes[0].text().unwrap();
    assert_eq!(spec.cold.caret, Some(custom_caret));
    assert_eq!(spec.cold.selection, custom_sel);
}

#[test]
fn prepare_text_sanitizes_secure_decorations_and_rejects_live_text_with_span_styles() {
    let hi_c = Color { r: 0.9, g: 0.8, b: 0.1, a: 1.0 };
    let st_c = Color { r: 0.9, g: 0.2, b: 0.2, a: 1.0 };

    // 1. Secure text_input clears strikes, highlights, and isolates on flatten.
    let pw = TextEdit::new("hunter2secret").secure();
    let field = text_input(&pw, TextStyle::new(14.0, 400.0))
        .single_line()
        .strike(2, 7, Some(st_c))
        .double_strike(2, 7, Some(st_c))
        .double_underline(2, 7, Some(st_c))
        .text_highlight(crate::TextHighlight::new(2..7, hi_c))
        .secure();
    let (nodes, _, _) = run_flatten(field, None);
    let fspec = nodes[0].text().unwrap();
    assert!(fspec.cold.strikes.is_empty(), "masked secure input must clear strikes");
    assert!(fspec.cold.double_strikes.is_empty(), "masked secure input must clear double_strikes");
    assert!(fspec.cold.double_underlines.is_empty(), "masked secure input must clear double_underlines");
    assert!(fspec.cold.highlights.is_empty(), "masked secure input must clear highlights");
    assert!(fspec.cold.isolates.is_empty(), "masked secure input must clear isolates");

    // 2. Revealed secure static label keeps highlights while open and clears them on exit conceal.
    struct Card {
        open: bool,
        hi_c: Color,
    }
    fn card_view(s: &Card, _: &mut Cx<Card>) -> El {
        let mut root = col().size(200.0, 80.0);
        if s.open {
            root = root.child(
                text("hunter2secret")
                    .key("sec")
                    .text_highlight(crate::TextHighlight::new(0..7, s.hi_c))
                    .secure()
                    .revealed(true)
                    .transition(crate::Transition::blur_replace()),
            );
        }
        root
    }
    let mut rt = Runtime::new(Card { open: true, hi_c }, card_view, (200.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let open_node = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("sec")).unwrap();
    assert_eq!(open_node.text().unwrap().cold.highlights.len(), 1);
    rt.update(|s, _| s.open = false);
    assert!(rt.frame(1.0 / 60.0));
    let exit_node = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("sec")).unwrap();
    assert!(rt.is_exiting(exit_node.id));
    assert!(
        exit_node.text().unwrap().cold.highlights.is_empty(),
        "exiting revealed secure label must clear highlights on conceal"
    );

    // 3. Byte-indexed span_styles (span_family / span_features) are incompatible with live_text.
    let live = crate::LiveText::new("updated");
    let (fam_nodes, _, _) = run_flatten(text("hello").span_family(0..5, "monospace").live_text(&live), None);
    assert!(
        fam_nodes[0].text().unwrap().cold.live.is_none(),
        "span_family must disable live_text rather than retaining stale byte ranges"
    );
    let (feat_nodes, _, _) = run_flatten(
        text("hello").span_features(0..5, [(*b"tnum", 1)]).live_text(&live),
        None,
    );
    assert!(
        feat_nodes[0].text().unwrap().cold.live.is_none(),
        "span_features must disable live_text rather than retaining stale byte ranges"
    );
}

#[test]
fn node_extra_pool_recycles_across_rebuilds_and_releases_on_rest() {
    #[cfg(target_pointer_width = "64")]
    assert!(std::mem::size_of::<Node>() <= 104, "Node must remain <= 104 bytes");

    types::NodeColdSlot::clear_extra_pool();
    fn view(tick: &u32, _: &mut Cx<u32>) -> El {
        let t = *tick;
        col().key("root").size(400.0, 600.0).children((0..1000).map(move |i| {
            text(format!("row {i} tick {t}")).key(format!("r{i}"))
        }))
    }

    let mut rt = Runtime::new(0u32, view, (400.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Second commit populates the pool with the first commit's dropped `Box<NodeExtra>`s.
    rt.update(|t, tx| {
        *t = 1;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    assert!(
        types::NodeColdSlot::extra_pool_len() >= 1000,
        "dropped commit-0 NodeExtra boxes must enter the recycle pool: {}",
        types::NodeColdSlot::extra_pool_len()
    );

    // Record every live `NodeExtra` address from commit 1, then run a steady commit 2 and commit 3:
    // steady rebuilds must allocate 0 new `Box<NodeExtra>`s and reuse pooled addresses.
    let ptrs_c1: HashSet<usize> = rt
        .tree
        .nodes
        .iter()
        .filter_map(|n| n.cold.extra().map(|p| std::ptr::from_ref(p).addr()))
        .collect();
    assert_eq!(ptrs_c1.len(), 1000);

    types::NodeColdSlot::reset_extra_pool_stats();
    rt.update(|t, tx| {
        *t = 2;
        tx.instant();
    });
    rt.frame(2.0 / 60.0);
    let (hits, misses) = types::NodeColdSlot::extra_pool_stats();
    assert_eq!(misses, 0, "steady 1,000-text-node rebuild must perform 0 Box<NodeExtra> allocs");
    assert!(hits >= 1000, "expected >= 1000 recycled NodeExtra hits, got {hits}");

    // Commit 3 reuses commit 1's exact heap boxes (ping-ponged back into the pool at commit 2).
    types::NodeColdSlot::reset_extra_pool_stats();
    rt.update(|t, tx| {
        *t = 3;
        tx.instant();
    });
    rt.frame(3.0 / 60.0);
    let (hits3, misses3) = types::NodeColdSlot::extra_pool_stats();
    assert_eq!(misses3, 0, "commit 3 steady rebuild must perform 0 Box<NodeExtra> allocs");
    assert!(hits3 >= 1000);
    let reused_from_c1 = rt
        .tree
        .nodes
        .iter()
        .filter_map(|n| n.cold.extra().map(|p| std::ptr::from_ref(p).addr()))
        .filter(|addr| ptrs_c1.contains(addr))
        .count();
    assert_eq!(reused_from_c1, 1000, "all 1,000 Box<NodeExtra> heap addresses must be recycled");

    rt.core_mut().sync_arena_gauges();
    if procwatch::gauges_enabled() {
        assert_eq!(
            types::NodeColdSlot::extra_pool_gauge_bytes(),
            types::NodeColdSlot::extra_pool_bytes(),
            "extra_pool gauge lease must match retained pool bytes"
        );
        assert!(types::NodeColdSlot::extra_pool_gauge_bytes() > 0);
    }

    // Idle `rest()` drains the recycle pool completely and releases its gauge lease to 0.
    rt.rest();
    assert_eq!(types::NodeColdSlot::extra_pool_len(), 0, "rest() must clear extra_pool");
    assert_eq!(types::NodeColdSlot::extra_pool_bytes(), 0, "rest() must free extra_pool backing Vec");
    assert_eq!(types::NodeColdSlot::extra_pool_gauge_bytes(), 0, "rest() must zero extra_pool gauge");
}

#[test]
fn node_extra_pool_drains_after_parked_memo_drops_on_rest() {
    types::NodeColdSlot::clear_extra_pool();
    fn view(show_tab: &bool, _: &mut Cx<bool>) -> El {
        let tab = show_tab.then(|| {
            memo("parked-extra-tab", 0u32, || {
                col()
                    .w_full()
                    .children((0..20).map(|i| text(format!("parked line {i}")).key(format!("t{i}"))))
            })
        });
        col().key("root").size(300.0, 200.0).children(tab)
    }

    let mut rt = Runtime::new(true, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|show, tx| {
        *show = false;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.commit.memo_reuse.parked.parked_id_count() >= 20, "memo tab must park");

    // `rest()` drops `commit.memo_reuse.parked` after `TreeState::rest()`; the post-rest hook must drain
    // boxes recycled by parked `Node` destructors back to 0 B and 0 gauge lease.
    rt.rest();
    assert_eq!(types::NodeColdSlot::extra_pool_len(), 0, "rest() must drain post-parked boxes");
    assert_eq!(types::NodeColdSlot::extra_pool_bytes(), 0);
    assert_eq!(types::NodeColdSlot::extra_pool_gauge_bytes(), 0);
}

#[test]
fn prepare_text_carries_shape_key_from_old_node_and_rekeys_on_any_change() {
    #[derive(Clone)]
    struct State {
        tick: u32,
        label: &'static str,
        size: f32,
        rtl: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut t = text(s.label).key("lbl").font(TextStyle::new(s.size, 400.0));
        if s.rtl {
            t = t.dir(crate::Direction::Rtl);
        }
        col()
            .key("root")
            .size(200.0, 80.0)
            .child(el().key(format!("tick:{}", s.tick)).size(10.0, 10.0))
            .child(t)
    }

    let mut rt = Runtime::new(
        State { tick: 0, label: "unchanged label", size: 14.0, rtl: false },
        view,
        (200.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let shape0 = rt
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("lbl"))
        .unwrap()
        .text_spec()
        .unwrap()
        .shape()
        .unwrap();

    // Sibling changes while `"lbl"` is rebuilt identically: carries `shape0` directly.
    rt.update(|s, _| s.tick = 1);
    rt.frame(1.0 / 60.0);
    let lbl1 = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("lbl")).unwrap().text_spec().unwrap();
    assert_eq!(lbl1.shape(), Some(shape0));
    assert_eq!(lbl1.shape_key(1.0), Some(shape0.1));

    // Content change recomputes shape key.
    rt.update(|s, _| s.label = "updated label");
    rt.frame(2.0 / 60.0);
    let lbl2 = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("lbl")).unwrap().text_spec().unwrap();
    assert_ne!(lbl2.shape().unwrap().1, shape0.1);
    assert_eq!(lbl2.shape_key(1.0), Some(lbl2.shape().unwrap().1));

    // Style change recomputes shape key.
    let shape2 = lbl2.shape().unwrap().1;
    rt.update(|s, _| s.size = 18.0);
    rt.frame(3.0 / 60.0);
    let lbl3 = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("lbl")).unwrap().text_spec().unwrap();
    assert_ne!(lbl3.shape().unwrap().1, shape2);
    assert_eq!(lbl3.shape_key(1.0), Some(lbl3.shape().unwrap().1));

    // Direction change recomputes shape key.
    let shape3 = lbl3.shape().unwrap().1;
    rt.update(|s, _| s.rtl = true);
    rt.frame(4.0 / 60.0);
    let lbl4 = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("lbl")).unwrap().text_spec().unwrap();
    assert_ne!(lbl4.shape().unwrap().1, shape3);
    assert_eq!(lbl4.shape_key(1.0), Some(lbl4.shape().unwrap().1));
}

fn assert_instances_bit_identical(
    a: &[crate::render::Instance],
    b: &[crate::render::Instance],
    label: &str,
) {
    assert_eq!(a.len(), b.len(), "{label}: instance count mismatch");
    for (idx, (ia, ib)) in a.iter().zip(b).enumerate() {
        assert_eq!(ia.rect.map(f32::to_bits), ib.rect.map(f32::to_bits), "{label}[{idx}].rect");
        assert_eq!(ia.radii.map(f32::to_bits), ib.radii.map(f32::to_bits), "{label}[{idx}].radii");
        assert_eq!(ia.fill.map(f32::to_bits), ib.fill.map(f32::to_bits), "{label}[{idx}].fill");
        assert_eq!(ia.border.map(f32::to_bits), ib.border.map(f32::to_bits), "{label}[{idx}].border");
        assert_eq!(ia.params.map(f32::to_bits), ib.params.map(f32::to_bits), "{label}[{idx}].params");
        if ia.kind() == Some(crate::render::Kind::Glyph) && ia.radii[3] == 0.0 {
            // Independent `TextSystem` glyph atlases can pack subpixel glyphs at different shelf
            // origins (`uv[0..2]`) across frames; compare the glyph mask extent (`uv[2..4]`).
            assert_eq!(
                [ia.uv[2], ia.uv[3]].map(f32::to_bits),
                [ib.uv[2], ib.uv[3]].map(f32::to_bits),
                "{label}[{idx}].uv[2..4]"
            );
        } else {
            assert_eq!(ia.uv.map(f32::to_bits), ib.uv.map(f32::to_bits), "{label}[{idx}].uv");
        }
        assert_eq!(ia.clip.map(f32::to_bits), ib.clip.map(f32::to_bits), "{label}[{idx}].clip");
        assert_eq!(ia.fade, ib.fade, "{label}[{idx}].fade");
    }
}

#[test]
fn plain_same_slot_reuse_matches_fresh_commit_and_rejects_mutations() {
    #[derive(Clone)]
    struct GridS {
        active: [usize; 2],
        custom_text: Option<(usize, &'static str)>,
        custom_pad: Option<(usize, f32)>,
        custom_opacity: Option<(usize, f32)>,
        renamed_key: Option<(usize, &'static str)>,
        clickable: Option<usize>,
        clicks: usize,
        fg: Option<Color>,
        uninked: bool,
    }

    const BG_BASE: Color = Color { r: 0.08, g: 0.1, b: 0.14, a: 1.0 };
    const BG_ACTIVE: Color = Color { r: 0.2, g: 0.4, b: 0.7, a: 1.0 };

    fn view(s: &GridS, cx: &mut crate::Cx<GridS>) -> El {
        if let Some(fg) = s.fg {
            cx.foreground(fg);
        }
        col().key("grid-root").w_full().h_full().gap(2.0).children((0..20).map(|r| {
            let base = r * 10;
            row().key(format!("gr-{r}")).gap(2.0).children((0..10).map(|c| {
                let idx = base + c;
                let key = match s.renamed_key {
                    Some((k, name)) if k == idx => name.to_owned(),
                    _ => format!("c-{idx}"),
                };
                let label = match s.custom_text {
                    Some((k, txt)) if k == idx => txt.to_owned(),
                    _ => format!("R{r}C{c}"),
                };
                let pad_x = match s.custom_pad {
                    Some((k, px)) if k == idx => px,
                    _ => 4.0,
                };
                let fill = if s.active.contains(&idx) { BG_ACTIVE } else { BG_BASE };
                let mut t = text(label).font(TextStyle::new(11.0, 400.0)).truncate();
                if !s.uninked {
                    t = t.color(Color::WHITE);
                }
                let mut cell = row()
                    .key(key)
                    .size(64.0, 28.0)
                    .px(pad_x)
                    .center_y()
                    .radius(3.0)
                    .fill(fill)
                    .child(t);
                if let Some((k, op)) = s.custom_opacity
                    && k == idx
                {
                    cell = cell.opacity(op);
                }
                if s.clickable == Some(idx) {
                    cell = cell.on_press(|st: &mut GridS| st.clicks += 1);
                }
                cell
            }))
        }))
    }

    let base_state = GridS {
        active: [0, 1],
        custom_text: None,
        custom_pad: None,
        custom_opacity: None,
        renamed_key: None,
        clickable: None,
        clicks: 0,
        fg: None,
        uninked: false,
    };

    let mut rt = crate::Runtime::new(base_state.clone(), view, (700.0, 640.0), Env::new(true, 2.0));
    rt.frame(0.0);

    // Switch active pair [0, 1] -> [2, 3]: 196 untouched cells + 4 unchanged unkeyed text children
    // + 19 untouched 10-child rows reuse (219 total), while mutated wrappers bump epoch.
    let epoch_of = |rt: &crate::Runtime<GridS>, k: &str| rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some(k)).unwrap().epoch();
    let epochs_before = [0, 1, 2, 3, 4].map(|i| epoch_of(&rt, &format!("c-{i}")));
    plain_reuse::reset_plain_slot_reuse_hits();
    rt.update(|s, tx| { tx.instant(); s.active = [2, 3]; });
    rt.frame(1.0 / 60.0);
    assert_eq!(plain_reuse::plain_slot_reuse_hits(), 219, "196 reused cells + 4 text children + 19 rows");
    for i in 0..4 { assert_ne!(epoch_of(&rt, &format!("c-{i}")), epochs_before[i], "c-{i} must miss wrapper reuse"); }
    assert_eq!(epoch_of(&rt, "c-4"), epochs_before[4], "untouched c-4 must keep its epoch");

    let mut fresh = crate::Runtime::new(rt.state.clone(), view, (700.0, 640.0), Env::new(true, 2.0));
    fresh.frame(0.0);
    assert_instances_bit_identical(rt.instances(), fresh.instances(), "toggle-2-of-200");
    assert_eq!(rt.a11y_json(), fresh.a11y_json(), "toggle-2-of-200 a11y");
    assert_eq!(rt.tree.nodes.len(), fresh.tree.nodes.len());
    for (i, (a, b)) in rt.tree.nodes.iter().zip(&fresh.tree.nodes).enumerate() {
        assert_eq!(a.path, b.path);
        assert_eq!(rt.node_local_of(a), fresh.node_local_of(b), "local rect mismatch at {}", a.path);
        assert_eq!(rt.node_target(i).map(f32::to_bits), fresh.node_target(i).map(f32::to_bits), "target mismatch at {}", a.path);
    }

    // Mutating text, padding, opacity, or key must NOT reuse the mutated cell and must match fresh.
    // Style/opacity mutations on a wrapper still allow its unchanged unkeyed text child to reuse
    // (219 hits with 19 untouched rows), whereas text and key mutations invalidate it (218 hits).
    let mutations: [(&str, &str, u64, fn(&mut GridS)); 4] = [
        ("mutate-text", "c-12", 218, |s| s.custom_text = Some((12, "UPDATED"))),
        ("mutate-padding", "c-13", 219, |s| s.custom_pad = Some((13, 10.0))),
        ("mutate-opacity", "c-14", 219, |s| s.custom_opacity = Some((14, 0.4))),
        ("mutate-key", "c-15-renamed", 218, |s| s.renamed_key = Some((15, "c-15-renamed"))),
    ];
    for (step, (label, target_key, expected_hits, mutate)) in mutations.into_iter().enumerate() {
        let prev_epoch = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some(target_key)).map(Node::epoch);
        plain_reuse::reset_plain_slot_reuse_hits();
        rt.update(|s, tx| {
            tx.instant();
            mutate(s);
        });
        rt.frame((step + 2) as f64 / 60.0);
        let hits = plain_reuse::plain_slot_reuse_hits();
        assert_eq!(hits, expected_hits, "{label}: unexpected reuse hit count (hits={hits})");
        if let Some(before) = prev_epoch && label != "mutate-text" {
            assert_ne!(epoch_of(&rt, target_key), before, "{label}: mutated wrapper {target_key} must miss reuse");
        }
        let mut ref_rt = crate::Runtime::new(rt.state.clone(), view, (700.0, 640.0), Env::new(true, 2.0));
        ref_rt.frame(0.0);
        assert_instances_bit_identical(rt.instances(), ref_rt.instances(), label);
        assert_eq!(rt.a11y_json(), ref_rt.a11y_json(), "{label} a11y");
    }

    // Adding an on_click handler must fail closed on the wrapper (unchanged unkeyed text child
    // still reuses) and deliver real click hits.
    let c16_epoch_before = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("c-16")).unwrap().epoch();
    plain_reuse::reset_plain_slot_reuse_hits();
    rt.update(|s, tx| {
        tx.instant();
        s.clickable = Some(16);
    });
    rt.frame(7.0 / 60.0);
    assert_eq!(plain_reuse::plain_slot_reuse_hits(), 219);
    let c16_epoch_after = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("c-16")).unwrap().epoch();
    assert_ne!(c16_epoch_after, c16_epoch_before, "clickable c-16 must miss wrapper reuse");
    rt.click("c-16");
    rt.frame(8.0 / 60.0);
    assert_eq!(rt.state.clicks, 1, "added on_click handler must fire after mutation");

    // Changing window foreground must invalidate un-inked text cells.
    let mut fg_rt = crate::Runtime::new(
        GridS { uninked: true, fg: Some(Color::WHITE), ..base_state },
        view,
        (700.0, 640.0),
        Env::new(true, 2.0),
    );
    fg_rt.frame(0.0);
    plain_reuse::reset_plain_slot_reuse_hits();
    fg_rt.update(|s, tx| {
        tx.instant();
        s.fg = Some(Color { r: 0.9, g: 0.2, b: 0.2, a: 1.0 });
    });
    fg_rt.frame(1.0 / 60.0);
    assert_eq!(plain_reuse::plain_slot_reuse_hits(), 0, "foreground change must invalidate un-inked cells");
    let mut fg_fresh = crate::Runtime::new(fg_rt.state.clone(), view, (700.0, 640.0), Env::new(true, 2.0));
    fg_fresh.frame(0.0);
    assert_instances_bit_identical(fg_rt.instances(), fg_fresh.instances(), "foreground-change");
}

#[test]
fn plain_same_slot_reuse_handles_multi_leaf_rows() {
    #[derive(Clone)]
    struct RowS {
        revs: Vec<u32>,
    }
    fn view(s: &RowS, _: &mut crate::Cx<RowS>) -> El {
        col().key("list").w_full().children(s.revs.iter().enumerate().map(|(i, &rev)| {
            row()
                .key(format!("r-{i}"))
                .w_full()
                .h(28.0)
                .px(8.0)
                .gap(8.0)
                .child(text(format!("Row {i}")).color(Color::WHITE))
                .child(text(format!("v{rev}")).color(Color::WHITE))
        }))
    }

    let mut rt = crate::Runtime::new(RowS { revs: vec![0; 40] }, view, (400.0, 600.0), Env::new(true, 2.0));
    rt.frame(0.0);

    plain_reuse::reset_plain_slot_reuse_hits();
    rt.update(|s, tx| {
        tx.instant();
        s.revs[7] = 1;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        plain_reuse::plain_slot_reuse_hits(),
        40,
        "39 untouched 2-leaf rows + 1 unchanged unkeyed label child in r-7 must reuse"
    );

    let mut fresh = crate::Runtime::new(rt.state.clone(), view, (400.0, 600.0), Env::new(true, 2.0));
    fresh.frame(0.0);
    assert_instances_bit_identical(rt.instances(), fresh.instances(), "multi-leaf-rows");
    assert_eq!(rt.a11y_json(), fresh.a11y_json());

    // Signed-zero float bit change (-0.0 vs +0.0) in fill must NOT reuse the mutated cell.
    struct ZeroS {
        neg: bool,
    }
    fn zero_view(s: &ZeroS, _: &mut crate::Cx<ZeroS>) -> El {
        let r = if s.neg { -0.0 } else { 0.0 };
        col().key("z-root").size(100.0, 40.0).child(
            row()
                .key("z-cell")
                .size(80.0, 24.0)
                .fill(Color { r, g: 0.0, b: 0.0, a: 1.0 }),
        )
    }
    let mut zrt = crate::Runtime::new(ZeroS { neg: false }, zero_view, (100.0, 40.0), Env::new(true, 1.0));
    zrt.frame(0.0);
    plain_reuse::reset_plain_slot_reuse_hits();
    zrt.update(|s, tx| {
        tx.instant();
        s.neg = true;
    });
    zrt.frame(1.0 / 60.0);
    assert_eq!(plain_reuse::plain_slot_reuse_hits(), 0, "signed-zero color bit mutation must miss reuse");

    // Moving a keyed child from a line-widget text parent to a plain container at the same path
    // must NOT opportunistically reuse the old slot (matching `keep_epoch.rs`).
    struct LwS {
        as_text_parent: bool,
    }
    fn lw_view(s: &LwS, _: &mut crate::Cx<LwS>) -> El {
        let kid = row().key("lw-kid").size(80.0, 20.0).fill(Color::WHITE);
        let host = if s.as_text_parent {
            text("host").key("lw-host").size(120.0, 60.0).line_widget(0, 20.0, kid)
        } else {
            col().key("lw-host").size(120.0, 60.0).child(kid)
        };
        col().key("lw-root").size(120.0, 60.0).child(host)
    }
    let mut lrt = crate::Runtime::new(LwS { as_text_parent: true }, lw_view, (120.0, 60.0), Env::new(true, 1.0));
    lrt.frame(0.0);
    plain_reuse::reset_plain_slot_reuse_hits();
    lrt.update(|s, tx| {
        tx.instant();
        s.as_text_parent = false;
    });
    lrt.frame(1.0 / 60.0);
    assert_eq!(
        plain_reuse::plain_slot_reuse_hits(),
        0,
        "child whose old parent had line_widget must not reuse across parent change"
    );
}

#[test]
fn inline_transition_presets_skip_node_cold_and_preserve_semantics() {
    let custom = crate::Transition::scale(0.9);
    let tree = col()
        .key("root")
        .size(200.0, 120.0)
        .child(el().key("unset").size(20.0, 20.0))
        .child(el().key("none").size(20.0, 20.0).transition(crate::Transition::none()))
        .child(el().key("ident").size(20.0, 20.0).transition(crate::Transition::identity()))
        .child(el().key("opac").size(20.0, 20.0).transition(crate::Transition::opacity()))
        .child(el().key("labeled").size(20.0, 20.0).label("L").transition(crate::Transition::none()))
        .child(el().key("traced").size(20.0, 20.0).transition(crate::Transition::none()).trace_name("row"))
        .child(el().key("neg-zero").size(20.0, 20.0).transition(crate::Transition::offset(-0.0, 0.0)))
        .child(el().key("overwritten").size(20.0, 20.0).transition(crate::Transition::none()).transition(custom))
        .child(el().key("custom").size(20.0, 20.0).transition(custom));

    let cloned = tree.clone();
    let (borrowed, tb, taffy_b) = run_flatten(&tree, None);
    let (owned_shared, ts, taffy_s) = run_flatten(cloned, None);
    let (owned, to, taffy_o) = run_flatten(tree, None);
    assert_nodes_match(&owned_shared, &ts, &borrowed, &tb, Some(&taffy_s), Some(&taffy_b));
    assert_nodes_match(&owned, &to, &borrowed, &tb, Some(&taffy_o), Some(&taffy_b));

    let by_key = |k: &str| owned.iter().find(|n| n.key.as_deref() == Some(k)).unwrap();
    for (k, expected) in [
        ("none", crate::Transition::none()),
        ("ident", crate::Transition::identity()),
        ("opac", crate::Transition::opacity()),
    ] {
        let n = by_key(k);
        assert!(n.cold.0.is_none(), "{k}: preset transition must allocate neither NodeExtra nor NodeCold");
        assert!(n.has_inline_transition());
        assert_eq!(n.transition(), Some(expected));
    }
    assert!(!by_key("unset").has_inline_transition());
    assert_eq!(by_key("unset").transition(), None);

    let labeled = by_key("labeled");
    assert!(!labeled.cold.is_empty());
    assert!(labeled.cold.transition.is_none(), "preset transition alongside label must not box Transition");
    assert_eq!(labeled.transition(), Some(crate::Transition::none()));

    let traced = by_key("traced");
    assert!(!traced.cold.rare.is_empty());
    assert!(traced.cold.transition.is_none(), "preset transition alongside trace_name must not box Transition");
    assert_eq!(traced.trace_name, Some("row"));
    assert_eq!(traced.transition(), Some(crate::Transition::none()));

    let neg_zero_node = by_key("neg-zero");
    assert!(!neg_zero_node.has_inline_transition(), "signed-zero offset must stay custom");
    assert_eq!(
        neg_zero_node.cold.transition.as_deref().unwrap().insertion.offset.x.to_bits(),
        (-0.0f32).to_bits(),
    );
    assert_eq!(
        neg_zero_node.transition().unwrap().insertion.offset.x.to_bits(),
        (-0.0f32).to_bits(),
    );

    let overwritten = by_key("overwritten");
    assert!(!overwritten.has_inline_transition(), "preset overwritten with custom must reset tag to cold");
    assert_eq!(overwritten.cold.transition.as_deref(), Some(&custom));
    assert_eq!(overwritten.transition(), Some(custom));

    let custom_node = by_key("custom");
    assert!(!custom_node.has_inline_transition());
    assert_eq!(custom_node.cold.transition.as_deref(), Some(&custom));
    assert_eq!(custom_node.transition(), Some(custom));

    // Packing a shared preset `ElRare` when `NodeRare` is required (e.g. `trace_name`) must borrow
    // `ElRare` and allocate no more than `trace_name` alone (zero `ElRare` or `Box<Transition>` clone).
    let empty_meta = || source::ColdMeta {
        custom_role: None,
        trace_namespace: None,
        memo: None,
        window_drag: crate::el::WindowDrag::None,
        ime_purpose: crate::ImePurpose::Normal,
        motion_overflow: None,
        hover_within_overflow: None,
        lang_overflow: None,
        mirror: false,
        mirror_shadows: false,
        pixel_aspect: None,
        aspect_fit: None,
        input: None,
        focus: crate::cold::Cold::NONE,
        static_scale: 1.0,
        time_scale: 1.0,
        scroll_chrome: None,
    };
    let mut warm = el().transition(crate::Transition::none()).trace_name("row");
    drop(cold::pack_cold_owned(std::mem::take(&mut warm.cold), empty_meta()));

    let mut plain_el = el().trace_name("row");
    let plain_slot = std::mem::take(&mut plain_el.cold);
    let before = crate::tooling::test_alloc::allocs();
    let plain_packed = cold::pack_cold_owned(plain_slot, empty_meta());
    let plain_allocs = crate::tooling::test_alloc::allocs() - before;
    drop(plain_packed);

    let mut preset_el = el().transition(crate::Transition::none()).trace_name("row");
    let preset_slot = std::mem::take(&mut preset_el.cold);
    assert!(preset_slot.rare.strong_count() >= 2, "preset ElRare must remain shared with TLS cache");
    let before = crate::tooling::test_alloc::allocs();
    let preset_packed = cold::pack_cold_owned(preset_slot, empty_meta());
    let preset_allocs = crate::tooling::test_alloc::allocs() - before;
    assert!(preset_packed.transition.is_none());
    assert_eq!(preset_packed.trace_name, Some("row"));
    assert_eq!(
        preset_allocs, plain_allocs,
        "shared preset ElRare must borrow instead of cloning ElRare / Box<Transition>",
    );
    drop(preset_packed);

    // Toggling between unset and inline presets invalidates paint epoch, skips stale plain_reuse,
    // and keeps `None` distinct from `Some(Transition::opacity())` (quiet_row in growth stacks).
    struct S { mode: u8, show_animated: bool }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let item = el().key("item").size(40.0, 20.0).fill(Color::WHITE);
        let item = match s.mode {
            1 => item.transition(crate::Transition::none()),
            2 => item.transition(crate::Transition::identity()),
            3 => item.transition(crate::Transition::opacity()),
            _ => item,
        };
        let mut stack = col().key("stack").w_full().growth(GrowthSpec::default());
        if s.show_animated {
            stack = stack
                .child(el().key("row-unset").size(40.0, 20.0).fill(Color::WHITE))
                .child(el().key("row-opac").size(40.0, 20.0).fill(Color::WHITE).transition(crate::Transition::opacity()));
        }
        col().key("root").size(200.0, 200.0).child(item).child(stack)
    }
    let mut rt = crate::Runtime::new(S { mode: 1, show_animated: false }, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let item_epoch = |rt: &crate::Runtime<S>| rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("item")).unwrap().epoch;
    let e_none = item_epoch(&rt);

    plain_reuse::reset_plain_slot_reuse_hits();
    rt.update(|s, tx| { tx.instant(); s.mode = 0; });
    rt.frame(1.0 / 60.0);
    assert_ne!(item_epoch(&rt), e_none, "clearing inline Transition::none must bump epoch");
    assert_eq!(plain_reuse::plain_slot_reuse_hits(), 0, "unset node must not plain-reuse inline Transition::none slot");
    let e_unset = item_epoch(&rt);

    rt.update(|s, tx| { tx.instant(); s.mode = 3; });
    rt.frame(2.0 / 60.0);
    assert_ne!(item_epoch(&rt), e_unset, "setting inline Transition::opacity must bump epoch");

    rt.update(|s, tx| { tx.animated(); s.show_animated = true; });
    rt.frame(3.0 / 60.0);
    let id_of = |k: &str| rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some(k)).unwrap().id;
    assert_eq!(rt.scene.phase(id_of("row-unset")), Some(PresencePhase::Present));
    assert!(matches!(rt.scene.phase(id_of("row-opac")), Some(PresencePhase::Entering)));
}

#[test]
fn inline_instant_motion_skips_node_cold_and_unblocks_plain_reuse() {
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<Node>(), 104);

    let custom = Anim::new(rune_motion::Curve::linear(0.25));
    let neg_zero = Anim { delay: -0.0, ..Anim::INSTANT };
    let tree = col()
        .key("root")
        .size(200.0, 120.0)
        .child(el().key("unset").size(20.0, 20.0))
        .child(el().key("frame").size(20.0, 20.0).frame_motion(Anim::INSTANT))
        .child(el().key("frame-spring").size(20.0, 20.0).frame_motion(Spring::NONE))
        .child(el().key("opac").size(20.0, 20.0).opacity_motion(Anim::INSTANT))
        .child(el().key("opac-spring").size(20.0, 20.0).opacity_motion(Spring::NONE))
        .child(el().key("both").size(20.0, 20.0).frame_motion(Anim::INSTANT).opacity_motion(Anim::INSTANT))
        .child(el().key("combo").size(20.0, 20.0).transition(crate::Transition::none()).frame_motion(Anim::INSTANT).opacity_motion(Spring::NONE))
        .child(el().key("labeled").size(20.0, 20.0).label("L").frame_motion(Anim::INSTANT))
        .child(el().key("traced").size(20.0, 20.0).frame_motion(Anim::INSTANT).opacity_motion(Anim::INSTANT).trace_name("row"))
        .child(el().key("neg-zero").size(20.0, 20.0).frame_motion(neg_zero))
        .child(el().key("to-custom").size(20.0, 20.0).frame_motion(Anim::INSTANT).frame_motion(custom))
        .child(el().key("to-instant").size(20.0, 20.0).frame_motion(custom).frame_motion(Anim::INSTANT))
        .child(el().key("custom").size(20.0, 20.0).frame_motion(custom).opacity_motion(custom));

    assert!(rune_core::render_used::layer_isolation_used());

    let cloned = tree.clone();
    let (borrowed, tb, taffy_b) = run_flatten(&tree, None);
    let (owned_shared, ts, taffy_s) = run_flatten(cloned, None);
    let (owned, to, taffy_o) = run_flatten(tree, None);
    assert_nodes_match(&owned_shared, &ts, &borrowed, &tb, Some(&taffy_s), Some(&taffy_b));
    assert_nodes_match(&owned, &to, &borrowed, &tb, Some(&taffy_o), Some(&taffy_b));

    let by_key = |k: &str| owned.iter().find(|n| n.key.as_deref() == Some(k)).unwrap();
    for (k, ef, eo, et) in [
        ("unset", false, false, None),
        ("frame", true, false, None),
        ("frame-spring", true, false, None),
        ("opac", false, true, None),
        ("opac-spring", false, true, None),
        ("both", true, true, None),
        ("combo", true, true, Some(crate::Transition::none())),
        ("to-instant", true, false, None),
    ] {
        let n = by_key(k);
        assert!(n.cold.0.is_none(), "{k}: instant motion must allocate neither NodeExtra nor NodeCold");
        assert_eq!(n.has_inline_frame_motion(), ef, "{k}: frame flag");
        assert_eq!(n.has_inline_opacity_motion(), eo, "{k}: opacity flag");
        assert_eq!(n.frame_motion(), ef.then_some(Anim::INSTANT), "{k}: frame_motion()");
        assert_eq!(n.opacity_motion(), eo.then_some(Anim::INSTANT), "{k}: opacity_motion()");
        assert_eq!(n.transition(), et, "{k}: transition()");
    }

    let labeled = by_key("labeled");
    assert!(!labeled.cold.is_empty());
    assert!(labeled.cold.rare.is_empty(), "instant frame_motion alongside label must not allocate NodeRare");
    assert!(labeled.has_inline_frame_motion());
    assert_eq!(labeled.frame_motion(), Some(Anim::INSTANT));

    let traced = by_key("traced");
    assert!(!traced.cold.rare.is_empty());
    assert!(traced.cold.frame_motion.is_none());
    assert!(traced.cold.opacity_motion.is_none());
    assert_eq!(traced.frame_motion(), Some(Anim::INSTANT));
    assert_eq!(traced.opacity_motion(), Some(Anim::INSTANT));

    let nz = by_key("neg-zero");
    assert!(!nz.has_inline_frame_motion());
    assert_eq!(nz.frame_motion().unwrap().delay.to_bits(), (-0.0f32).to_bits());

    let to_custom = by_key("to-custom");
    assert!(!to_custom.has_inline_frame_motion());
    assert_eq!(to_custom.frame_motion(), Some(custom));

    let custom_node = by_key("custom");
    assert!(!custom_node.has_inline_frame_motion());
    assert!(!custom_node.has_inline_opacity_motion());
    assert_eq!(custom_node.frame_motion(), Some(custom));
    assert_eq!(custom_node.opacity_motion(), Some(custom));

    // Shared instant-motion `ElRare` borrows instead of cloning when `NodeRare` is needed.
    let empty_meta = || source::ColdMeta {
        custom_role: None, trace_namespace: None, memo: None,
        window_drag: crate::el::WindowDrag::None, ime_purpose: crate::ImePurpose::Normal,
        motion_overflow: None, hover_within_overflow: None, lang_overflow: None,
        mirror: false, mirror_shadows: false, pixel_aspect: None, aspect_fit: None,
        input: None, focus: crate::cold::Cold::NONE, static_scale: 1.0, time_scale: 1.0,
        scroll_chrome: None,
    };
    let mut warm = el().frame_motion(Anim::INSTANT).opacity_motion(Anim::INSTANT).trace_name("row");
    drop(cold::pack_cold_owned(std::mem::take(&mut warm.cold), empty_meta()));
    let mut plain_el = el().trace_name("row");
    let plain_slot = std::mem::take(&mut plain_el.cold);
    let before = crate::tooling::test_alloc::allocs();
    let plain_packed = cold::pack_cold_owned(plain_slot, empty_meta());
    let plain_allocs = crate::tooling::test_alloc::allocs() - before;
    drop(plain_packed);
    let mut preset_el = el().frame_motion(Anim::INSTANT).opacity_motion(Anim::INSTANT).trace_name("row");
    let preset_slot = std::mem::take(&mut preset_el.cold);
    assert!(preset_slot.rare.strong_count() >= 2);
    let before = crate::tooling::test_alloc::allocs();
    let preset_packed = cold::pack_cold_owned(preset_slot, empty_meta());
    let preset_allocs = crate::tooling::test_alloc::allocs() - before;
    assert!(preset_packed.frame_motion.is_none());
    assert!(preset_packed.opacity_motion.is_none());
    assert_eq!(preset_allocs, plain_allocs);
    drop(preset_packed);

    // `plain_reuse` hits on unchanged instant-motion nodes and misses + bumps epoch on transitions.
    struct S { mode: u8, tick: u32 }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let custom = Anim::new(rune_motion::Curve::linear(0.25));
        let base = el().key("item").size(40.0, 20.0).fill(Color::WHITE);
        let item = match s.mode {
            1 => base.frame_motion(Anim::INSTANT),
            2 => base.opacity_motion(Anim::INSTANT),
            3 => base.frame_motion(Spring::NONE).opacity_motion(Anim::INSTANT),
            4 => base.frame_motion(custom).opacity_motion(custom),
            _ => base,
        };
        let dirty = el().key("dirty").size(if s.tick % 2 == 0 { 10.0 } else { 20.0 }, 10.0);
        col().key("root").size(200.0, 200.0).child(item).child(dirty)
    }
    let mut rt = crate::Runtime::new(S { mode: 1, tick: 0 }, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut t = 0.0;
    fn item_of(rt: &crate::Runtime<S>) -> &Node {
        rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("item")).unwrap()
    }
    let mut step = |rt: &mut crate::Runtime<S>, next_mode: u8| -> (u64, u32) {
        plain_reuse::reset_plain_slot_reuse_hits();
        t += 1.0 / 60.0;
        rt.update(|s, tx| { tx.instant(); s.mode = next_mode; s.tick += 1; });
        rt.frame(t);
        (plain_reuse::plain_slot_reuse_hits(), item_of(rt).epoch)
    };

    let e1 = item_of(&rt).epoch;
    let (hits, e1_same) = step(&mut rt, 1);
    assert_eq!(hits, 1, "unchanged instant frame_motion must hit plain_reuse");
    assert_eq!(e1_same, e1);
    assert!(item_of(&rt).cold.0.is_none() && item_of(&rt).has_inline_frame_motion());

    let (hits, e2) = step(&mut rt, 2);
    assert_eq!(hits, 0, "frame -> opacity instant must miss plain_reuse");
    assert_ne!(e2, e1);
    assert!(item_of(&rt).cold.0.is_none() && !item_of(&rt).has_inline_frame_motion() && item_of(&rt).has_inline_opacity_motion());

    let (hits, e2_same) = step(&mut rt, 2);
    assert_eq!(hits, 1, "unchanged instant opacity_motion must hit plain_reuse");
    assert_eq!(e2_same, e2);

    let (hits, e3) = step(&mut rt, 3);
    assert_eq!(hits, 0);
    assert_ne!(e3, e2);
    assert!(item_of(&rt).cold.0.is_none() && item_of(&rt).has_inline_frame_motion() && item_of(&rt).has_inline_opacity_motion());

    let (hits, e3_same) = step(&mut rt, 3);
    assert_eq!(hits, 1, "unchanged instant frame+opacity must hit plain_reuse");
    assert_eq!(e3_same, e3);

    let (hits, e0) = step(&mut rt, 0);
    assert_eq!(hits, 0, "instant -> none must miss plain_reuse");
    assert_ne!(e0, e3);
    assert!(item_of(&rt).cold.0.is_none() && !item_of(&rt).has_inline_cold() && item_of(&rt).frame_motion().is_none() && item_of(&rt).opacity_motion().is_none());

    let (hits, e4) = step(&mut rt, 4);
    assert_eq!(hits, 0, "none -> custom must miss plain_reuse");
    assert_ne!(e4, e0);
    assert!(!item_of(&rt).has_inline_cold() && item_of(&rt).frame_motion() == Some(custom) && item_of(&rt).opacity_motion() == Some(custom));

    let (hits, e3_back) = step(&mut rt, 3);
    assert_eq!(hits, 0, "custom -> instant must miss plain_reuse");
    assert_ne!(e3_back, e4);
    assert!(item_of(&rt).cold.0.is_none() && item_of(&rt).has_inline_frame_motion() && item_of(&rt).has_inline_opacity_motion());
}
