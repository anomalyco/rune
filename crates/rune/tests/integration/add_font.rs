//! Headless `Runtime` tests for runtime font registration via `Tx::add_font` and
//! `Runtime::add_font`: immediate layout invalidation, memo rebuilds, `measure`/`font_epoch`
//! propagation, multi-runtime follow, new windows, RTL text, and duplicate/invalid no-ops.

use std::cell::Cell;

use rune::text::{TextSystem, font_epoch, measure};
use rune::{App, AppSpec, Direction, El, Env, Family, Runtime, TextStyle, Tx, col, memo, row, text};

const INTER: &[u8] = include_bytes!("../../assets/Inter-Regular.ttf");
const INTER_SEMIBOLD: &[u8] = include_bytes!("../../assets/Inter-SemiBold.ttf");
const PLEX: &[u8] = include_bytes!("../../assets/IBMPlexMono-Regular.ttf");
const GEIST_MONO: &[u8] = include_bytes!("../../../../www/public/fonts/geist-mono.ttf");
static ONLY_INTER: &[&[u8]] = &[INTER];

thread_local! {
    static MEMO_BUILDS: Cell<u32> = const { Cell::new(0) };
}

const STYLE: TextStyle = TextStyle::new(14.0, 400.0);

fn view(_: &(), _: &mut rune::Cx<()>) -> El {
    col().children([
        row().child(text("iiiiiiiiii 0123456789").key("sans").font(STYLE)),
        row().child(memo("card", 0, || {
            MEMO_BUILDS.set(MEMO_BUILDS.get() + 1);
            row().child(text("Memoized iiiiiiiiii").key("memo").font(STYLE))
        })),
        row().child(text("iiiiiiiiii named").key("named").font(STYLE.family(Family::Named("Geist Mono")))),
        row().child(text("שלום iiiiiiiiii").key("rtl").dir(Direction::Rtl).font(STYLE)),
    ])
}

fn launch(fonts: &[&'static [u8]], families: (&str, &str)) -> Runtime<()> {
    let ts = TextSystem::new(fonts, families);
    let mut rt = Runtime::with_text((), view, (600.0, 400.0), Env::new(true, 2.0), ts);
    rt.frame(0.0);
    rt
}

fn width_of(rt: &Runtime<()>, key: &str) -> f32 {
    rt.elements()
        .iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key}"))
        .target[2]
}

#[test]
fn tx_and_runtime_add_font_register_invalidate_deduplicate_and_propagate() {
    crate::support::run_isolated(
        "add_font::tx_and_runtime_add_font_register_invalidate_deduplicate_and_propagate",
        tx_and_runtime_add_font_register_invalidate_deduplicate_and_propagate_body,
    );
}

fn tx_and_runtime_add_font_register_invalidate_deduplicate_and_propagate_body() {
    // Baseline: an app with only Inter does not change when idle or given invalid font bytes.
    let mut rt = launch(&[INTER], ("Inter", "Inter"));
    let mut peer = launch(&[INTER], ("Inter", "Inter"));
    rt.frame(1.0 / 120.0);
    let sans_before = width_of(&rt, "sans");
    let memo_before = width_of(&rt, "memo");
    let named_before = width_of(&rt, "named");
    let rtl_before = width_of(&rt, "rtl");
    let epoch0 = font_epoch();
    let builds0 = MEMO_BUILDS.get();
    let commits0 = rt.stats.commits;

    // Empty and invalid bytes do nothing and never ask for a frame.
    let stale_empty = rt.update_if(|_, tx| {
        assert!(tx.add_font(&[][..]).is_empty());
        assert!(tx.add_font(b"corrupt font bytes".to_vec()).is_empty());
        false
    });
    assert!(!stale_empty, "invalid font bytes must not mark runtime stale");
    assert!(rt.add_font(&[][..]).is_empty());
    assert!(rt.add_font(b"also invalid".as_slice()).is_empty());
    assert_eq!(font_epoch(), epoch0);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.stats.commits, commits0, "no commit on invalid add_font");
    assert_eq!(MEMO_BUILDS.get(), builds0, "no memo rebuild on invalid add_font");

    // 1) `Tx::add_font` + `Tx::set_font_families` in the same handler.
    let fresh_plex = launch(&[INTER, PLEX], ("IBM Plex Mono", "IBM Plex Mono"));
    let want_sans = width_of(&fresh_plex, "sans");
    let want_memo = width_of(&fresh_plex, "memo");

    let mut returned = Vec::new();
    let stale_add = rt.update_if(|_, tx| {
        returned = tx.add_font(PLEX);
        if let Some(family) = returned.first() {
            tx.set_font_families(family.clone(), family.clone());
        }
        false
    });
    assert_eq!(returned, vec!["IBM Plex Mono"]);
    assert!(stale_add, "adding a font and switching slots asks for a frame");
    let epoch1 = font_epoch();
    assert_ne!(epoch1, epoch0);

    rt.frame(1.0 / 120.0);
    assert_eq!(rt.font_families(), ("IBM Plex Mono", "IBM Plex Mono"));
    assert_eq!(width_of(&rt, "sans"), want_sans, "matches fresh launch width");
    assert_eq!(width_of(&rt, "memo"), want_memo, "memoized subtree rebuilt in new font");
    assert!((width_of(&rt, "sans") - sans_before).abs() > 10.0);
    assert!((width_of(&rt, "memo") - memo_before).abs() > 5.0);
    assert!((width_of(&rt, "rtl") - rtl_before).abs() > 5.0, "RTL line relayouts in new font");
    assert!(MEMO_BUILDS.get() > builds0);

    let measured_sans = measure("iiiiiiiiii 0123456789", &[], STYLE, None).0;
    assert!((measured_sans - want_sans).abs() < 0.51, "measure matches runtime: {measured_sans} vs {want_sans}");

    // Peer runtime on the same thread follows on its next frame.
    peer.frame(1.0 / 120.0);
    assert_eq!(width_of(&peer, "sans"), want_sans);

    // Duplicate `Tx::add_font` returns family names but asks for no frame and rebuilds nothing.
    let builds_dup = MEMO_BUILDS.get();
    let commits_dup = rt.stats.commits;
    let mut dup_names = Vec::new();
    let stale_dup = rt.update_if(|_, tx| {
        dup_names = tx.add_font(PLEX.to_vec());
        false
    });
    assert_eq!(dup_names, vec!["IBM Plex Mono"]);
    assert!(!stale_dup, "duplicate font bytes must not mark runtime stale");
    assert_eq!(font_epoch(), epoch1);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.stats.commits, commits_dup);
    assert_eq!(MEMO_BUILDS.get(), builds_dup);

    // 2) `Tx::add_font` alone (without `set_font_families`) updates elements already using `Family::Named`.
    let mut geist_names = Vec::new();
    let stale_named = rt.update_if(|_, tx| {
        geist_names = tx.add_font(GEIST_MONO);
        false
    });
    assert_eq!(geist_names, vec!["Geist Mono"]);
    assert!(stale_named, "new runtime font marks runtime stale even without set_font_families");
    let epoch2 = font_epoch();
    assert_ne!(epoch2, epoch1);
    rt.frame(1.0 / 120.0);
    let named_after = width_of(&rt, "named");
    assert!((named_after - named_before).abs() > 10.0, "Family::Named updated: {named_before} -> {named_after}");

    // 3) `Runtime::add_font` outside a handler returns existing families on duplicate without invalidating.
    let commits_rt_dup = rt.stats.commits;
    assert_eq!(rt.add_font(GEIST_MONO), vec!["Geist Mono"]);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.stats.commits, commits_rt_dup);

    // 4) A new window opened after `add_font` starts with the runtime-registered fonts available.
    let mut spec = AppSpec::new("runtime-fonts", (600.0, 400.0), || (), view);
    spec.fonts = ONLY_INTER;
    spec.families = ("Inter", "Inter");
    let mut new_win = App::new(spec).headless_runtime((600.0, 400.0), Env::new(true, 2.0));
    new_win.frame(0.0);
    assert_eq!(width_of(&new_win, "sans"), want_sans);
    assert_eq!(width_of(&new_win, "named"), named_after);

    // 5) Pre-commit Tx::read_elements keeps presented text_size/text_cut when a runtime font
    //    arrives between frames (another window or thread calling add_font).
    #[derive(Default)]
    struct ReadState {
        trunc_size: Option<[f32; 2]>,
        trunc_cut: bool,
    }
    fn read_view(_: &ReadState, _: &mut rune::Cx<ReadState>) -> El {
        col().gap(8.0).children([
            row().w(90.0).child(text("Long label that truncates cleanly").key("sample-trunc").font(STYLE).truncate()),
            row().key("inspect-btn").size(120.0, 28.0)
                .on_press(|_: &mut ReadState, tx: &mut Tx| {
                    tx.read_elements::<ReadState>(|s, elements, _| {
                        if let Some(e) = elements.iter().find(|e| e.key.as_deref() == Some("sample-trunc")) {
                            s.trunc_size = e.text_size;
                            s.trunc_cut = e.text_cut;
                        }
                    });
                })
                .child(text("Inspect").font(STYLE)),
        ])
    }
    let mut reader = Runtime::with_text(
        ReadState::default(),
        read_view,
        (560.0, 320.0),
        Env::new(true, 1.0),
        TextSystem::new(&[INTER], ("Inter", "Inter")),
    );
    reader.frame(0.0);
    let (x, y) = reader.find("inspect-btn").unwrap();
    reader.pointer_down(x, y);
    reader.pointer_up(x, y);
    assert!(!rune::text::add_font(INTER_SEMIBOLD).is_empty());
    reader.frame(1.0 / 60.0);
    assert!(reader.state.trunc_size.is_some(), "Tx::read_elements must see presented text_size when a runtime font arrives");
    assert!(reader.state.trunc_cut, "Tx::read_elements must see presented text_cut when a runtime font arrives");

    // 6) A runtime font registered inside `AppSpec::setup` is immediately visible to
    //    `rune::text::measure` on the lent window `TextSystem` and stays warm into frame 0.
    std::thread::spawn(|| {
        const SAMPLE: &str = "iiiiiiiiii setup geist";
        const NAMED_STYLE: TextStyle = TextStyle::new(14.0, 400.0).family(Family::Named("Geist Mono"));

        #[derive(Default)]
        struct SetupFontState {
            setup_w: f32,
            view_w: Cell<f32>,
        }

        fn setup_font_view(s: &SetupFontState, _: &mut rune::Cx<SetupFontState>) -> El {
            s.view_w.set(measure(SAMPLE, &[], NAMED_STYLE, None).0);
            col().child(row().child(text(SAMPLE).key("setup-named").font(NAMED_STYLE)))
        }

        let mut setup_spec = AppSpec::new("setup-add-font", (600.0, 200.0), SetupFontState::default, setup_font_view);
        setup_spec.fonts = ONLY_INTER;
        setup_spec.families = ("Inter", "Inter");
        setup_spec.setup = Some(|s, _| {
            assert!(!rune::text::add_font(GEIST_MONO).is_empty());
            s.setup_w = measure(SAMPLE, &[], NAMED_STYLE, None).0;
        });

        let mut rt = App::new(setup_spec).headless_runtime((600.0, 200.0), Env::new(true, 1.0));
        let shaped_after_setup = rt.text.shaped;
        assert!(shaped_after_setup >= 1, "setup must shape directly on the window's TextSystem");
        assert!(rt.text.cached_layout_count() >= 1);
        rt.frame(0.0);
        assert_eq!(rt.text.shaped, shaped_after_setup, "first frame must reuse layout shaped in setup");
        assert_eq!(rt.state.setup_w, rt.state.view_w.get());
        let el_w = rt
            .elements()
            .iter()
            .find(|e| e.key.as_deref() == Some("setup-named"))
            .unwrap()
            .target[2];
        assert!((rt.state.setup_w - el_w).abs() < 0.6, "setup={} vs el={el_w}", rt.state.setup_w);
    })
    .join()
    .unwrap();
}

#[test]
fn tx_and_runtime_add_static_font_register_deduplicate_and_invalidate() {
    crate::support::run_isolated(
        "add_font::tx_and_runtime_add_static_font_register_deduplicate_and_invalidate",
        tx_and_runtime_add_static_font_register_deduplicate_and_invalidate_body,
    );
}

fn tx_and_runtime_add_static_font_register_deduplicate_and_invalidate_body() {
    let mut rt = launch(&[INTER], ("Inter", "Inter"));
    rt.frame(1.0 / 120.0);
    let sans_before = width_of(&rt, "sans");
    let named_before = width_of(&rt, "named");
    let epoch0 = font_epoch();

    // Empty and invalid static slices are no-ops.
    let stale_bad = rt.update_if(|_, tx| {
        assert!(tx.add_static_font(&[]).is_empty());
        assert!(tx.add_static_font(b"bad static font").is_empty());
        false
    });
    assert!(!stale_bad);
    assert!(rt.add_static_font(&[]).is_empty());
    assert_eq!(font_epoch(), epoch0);

    // `Tx::add_static_font` registers zero-copy static bytes and invalidates layouts.
    let mut returned = Vec::new();
    let stale_add = rt.update_if(|_, tx| {
        returned = tx.add_static_font(PLEX);
        if let Some(family) = returned.first() {
            tx.set_font_families(family.clone(), family.clone());
        }
        false
    });
    assert_eq!(returned, vec!["IBM Plex Mono"]);
    assert!(stale_add);
    let epoch1 = font_epoch();
    assert_ne!(epoch1, epoch0);
    rt.frame(1.0 / 120.0);
    assert!((width_of(&rt, "sans") - sans_before).abs() > 10.0);

    // Repeat static and owned calls deduplicate with zero invalidation.
    let commits_dup = rt.stats.commits;
    let stale_dup = rt.update_if(|_, tx| {
        assert_eq!(tx.add_static_font(PLEX), vec!["IBM Plex Mono"]);
        assert_eq!(tx.add_font(PLEX.to_vec()), vec!["IBM Plex Mono"]);
        false
    });
    assert!(!stale_dup);
    assert_eq!(font_epoch(), epoch1);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.stats.commits, commits_dup);

    // `Runtime::add_static_font` updates `Family::Named` immediately and deduplicates repeats.
    assert_eq!(rt.add_static_font(GEIST_MONO), vec!["Geist Mono"]);
    let epoch2 = font_epoch();
    assert_ne!(epoch2, epoch1);
    rt.frame(1.0 / 120.0);
    let named_after = width_of(&rt, "named");
    assert!((named_after - named_before).abs() > 10.0);

    let commits_rt_dup = rt.stats.commits;
    assert_eq!(rt.add_static_font(GEIST_MONO), vec!["Geist Mono"]);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.stats.commits, commits_rt_dup);
}

fn make_pua_test_font(family: &str, codepoints: &[char]) -> &'static [u8] {
    let num = u16::from_be_bytes([PLEX[4], PLEX[5]]) as usize;
    let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::with_capacity(num);
    for rec in PLEX[12..12 + num * 16].as_chunks::<16>().0 {
        let tag: [u8; 4] = [rec[0], rec[1], rec[2], rec[3]];
        let off = u32::from_be_bytes([rec[8], rec[9], rec[10], rec[11]]) as usize;
        let len = u32::from_be_bytes([rec[12], rec[13], rec[14], rec[15]]) as usize;
        tables.push((tag, PLEX[off..off + len].to_vec()));
    }
    let mut cps: Vec<u32> = codepoints.iter().map(|&c| c as u32).collect();
    cps.sort_unstable();
    cps.dedup();
    let sub_len = (16 + 12 * cps.len()) as u32;
    let mut cmap = Vec::with_capacity(12 + sub_len as usize);
    cmap.extend_from_slice(&0u16.to_be_bytes());
    cmap.extend_from_slice(&1u16.to_be_bytes());
    cmap.extend_from_slice(&3u16.to_be_bytes());
    cmap.extend_from_slice(&10u16.to_be_bytes());
    cmap.extend_from_slice(&12u32.to_be_bytes());
    cmap.extend_from_slice(&12u16.to_be_bytes());
    cmap.extend_from_slice(&0u16.to_be_bytes());
    cmap.extend_from_slice(&sub_len.to_be_bytes());
    cmap.extend_from_slice(&0u32.to_be_bytes());
    cmap.extend_from_slice(&(cps.len() as u32).to_be_bytes());
    for (i, cp) in cps.into_iter().enumerate() {
        cmap.extend_from_slice(&cp.to_be_bytes());
        cmap.extend_from_slice(&cp.to_be_bytes());
        cmap.extend_from_slice(&((i as u32) + 1).to_be_bytes());
    }
    let ps = family.replace(' ', "");
    let entries: [(u16, &str); 5] = [
        (1, family),
        (2, "Regular"),
        (4, family),
        (6, &ps),
        (16, family),
    ];
    let mut str_data = Vec::new();
    let mut records = Vec::new();
    for (name_id, val) in entries {
        let offset = str_data.len() as u16;
        for u in val.encode_utf16() {
            str_data.extend_from_slice(&u.to_be_bytes());
        }
        let len = (str_data.len() as u16) - offset;
        records.push((name_id, len, offset));
    }
    let storage_off = (6 + records.len() * 12) as u16;
    let mut name = Vec::with_capacity(storage_off as usize + str_data.len());
    name.extend_from_slice(&0u16.to_be_bytes());
    name.extend_from_slice(&(records.len() as u16).to_be_bytes());
    name.extend_from_slice(&storage_off.to_be_bytes());
    for (name_id, len, offset) in records {
        name.extend_from_slice(&3u16.to_be_bytes());
        name.extend_from_slice(&1u16.to_be_bytes());
        name.extend_from_slice(&0x0409u16.to_be_bytes());
        name.extend_from_slice(&name_id.to_be_bytes());
        name.extend_from_slice(&len.to_be_bytes());
        name.extend_from_slice(&offset.to_be_bytes());
    }
    name.extend_from_slice(&str_data);
    tables.retain(|(tag, _)| !matches!(tag, b"cmap" | b"name"));
    tables.push((*b"cmap", cmap));
    tables.push((*b"name", name));
    tables.sort_by_key(|(tag, _)| *tag);

    let count = tables.len() as u16;
    let mut entry_sel = 0u16;
    while (1u16 << (entry_sel + 1)) <= count {
        entry_sel += 1;
    }
    let search_range = (1u16 << entry_sel) * 16;
    let range_shift = count * 16 - search_range;
    let mut out = Vec::new();
    out.extend_from_slice(&[0, 1, 0, 0]);
    out.extend_from_slice(&count.to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_sel.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());
    let mut offset = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        out.extend_from_slice(tag);
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&(offset as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        offset += (data.len() + 3) & !3;
    }
    for (_, data) in tables {
        out.extend_from_slice(&data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    Box::leak(out.into_boxed_slice())
}

fn layout_has_zero_notdef(ts: &mut TextSystem, sample: &str, expected_ptr: *const u8) -> bool {
    let layout = ts.layout_rich(sample, &[], STYLE, 1.0, None);
    let mut saw_glyph = false;
    let mut saw_ptr = false;
    for line in layout.lines() {
        for item in line.items() {
            if let rune::text::parley::PositionedLayoutItem::GlyphRun(gr) = item {
                if std::ptr::eq(gr.run().font().data.as_ref().as_ptr(), expected_ptr) {
                    saw_ptr = true;
                }
                for g in gr.glyphs() {
                    saw_glyph = true;
                    if g.id == 0 {
                        return false;
                    }
                }
            }
        }
    }
    saw_glyph && saw_ptr
}

#[test]
fn global_lazy_pua_fonts_materialize_across_windows_and_additive_subsets() {
    crate::support::run_isolated(
        "add_font::global_lazy_pua_fonts_materialize_across_windows_and_additive_subsets",
        global_lazy_pua_fonts_materialize_across_windows_and_additive_subsets_body,
    );
}

fn global_lazy_pua_fonts_materialize_across_windows_and_additive_subsets_body() {
    let subset_a = make_pua_test_font("Global Lazy PUA Icons", &['\u{E0A0}']);
    let subset_b = make_pua_test_font("Global Lazy PUA Icons", &['\u{F120}']);
    let batch: &'static [&'static [u8]] = Box::leak(vec![subset_a, subset_b].into_boxed_slice());

    fn pua_view(s: &String, _: &mut rune::Cx<String>) -> El {
        col().child(row().child(text(s.as_str()).key("pua").font(STYLE)))
    }

    let mut spec = AppSpec::new("lazy-pua", (400.0, 200.0), || "plain ascii".to_owned(), pua_view);
    spec.fonts = ONLY_INTER;
    spec.families = ("Inter", "Inter");

    let mut win1 = App::new(spec).lazy_pua_fonts(batch).headless_runtime((400.0, 200.0), Env::new(true, 1.0));
    let mut spec2 = AppSpec::new("lazy-pua-2", (400.0, 200.0), || "plain ascii".to_owned(), pua_view);
    spec2.fonts = ONLY_INTER;
    spec2.families = ("Inter", "Inter");
    let mut win2 = App::new(spec2).headless_runtime((400.0, 200.0), Env::new(true, 1.0));

    let epoch_before = font_epoch();
    win1.frame(0.0);
    win2.frame(0.0);
    assert_eq!(
        font_epoch(),
        epoch_before,
        "non-PUA frames must NOT materialize global lazy PUA fonts",
    );

    // First PUA glyph in win1 materializes both additive subsets synchronously before shaping.
    win1.update(|s, _| *s = "git \u{E0A0} \u{F120}".to_owned());
    win1.frame(1.0 / 60.0);
    assert_ne!(font_epoch(), epoch_before, "first PUA glyph must materialize and bump font_epoch");
    assert!(
        layout_has_zero_notdef(&mut win1.text, "\u{E0A0}", subset_a.as_ptr()),
        "win1 must resolve subset A zero-copy with zero .notdef",
    );
    assert!(
        layout_has_zero_notdef(&mut win1.text, "\u{F120}", subset_b.as_ptr()),
        "win1 must resolve subset B zero-copy with zero .notdef (additive, not overwritten)",
    );

    // Sibling win2 shaping PUA on its very first PUA frame adopts the faces synchronously.
    assert!(
        layout_has_zero_notdef(&mut win2.text, "\u{E0A0}", subset_a.as_ptr()),
        "win2 must adopt materialized lazy PUA subset A before shaping frame 1",
    );
    assert!(
        layout_has_zero_notdef(&mut win2.text, "\u{F120}", subset_b.as_ptr()),
        "win2 must adopt materialized lazy PUA subset B before shaping frame 1",
    );

    // Late global registration after a prior `.notdef` PUA layout invalidates and resolves cleanly.
    let late_c = make_pua_test_font("Global Lazy Late Icons", &['\u{F200}']);
    let late_batch: &'static [&'static [u8]] = Box::leak(vec![late_c].into_boxed_slice());
    let _ = win1.text.layout_rich("late \u{F200}", &[], STYLE, 1.0, None);
    rune::text::register_lazy_pua_fonts(late_batch);
    assert!(
        layout_has_zero_notdef(&mut win1.text, "late \u{F200}", late_c.as_ptr()),
        "late register_lazy_pua_fonts must invalidate prior .notdef cache and resolve on frame 1",
    );
}
