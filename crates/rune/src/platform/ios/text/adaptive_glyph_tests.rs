//! Host-runnable unit tests for `AdaptiveGlyph` / `El::on_adaptive_glyph`, iOS `UITextInput`
//! `supportsAdaptiveImageGlyph` trait gating, secure-field & inherited-subtree suppression,
//! payload byte-cap rejection, UTF-16 replacement-range mapping (including `NSNotFound` and
//! split-surrogate rejection), runtime queued delivery, `El`/`Node` hot-struct sizes, and
//! runtime-probed Objective-C selector wiring.

use crate::edit::{ImeText, TextEdit};
use crate::runtime::{KeyboardEdit, Node};
use crate::{
    AdaptiveGlyph, Cx, El, Env, ImePurpose, InputMode, Runtime, TextStyle, TouchPhase, col, el,
    text_input,
};

use super::adaptive_glyph::{
    MAX_ADAPTIVE_GLYPH_BYTES, ResolvedReplacement, is_valid_image_byte_len,
    map_replacement_ns_range, map_replacement_range, prepare_adaptive_glyph_edits,
};
use super::doc::{DocKind, TextDoc};
use super::session::{SessionEffect, SessionManager, sample_runtime};
use super::traits::TextTraits;
use super::writing_tools::NS_NOT_FOUND_USIZE;

const ALL_MODES: [InputMode; 8] = [
    InputMode::Text,
    InputMode::Email,
    InputMode::Url,
    InputMode::Search,
    InputMode::Numeric,
    InputMode::Decimal,
    InputMode::Tel,
    InputMode::None,
];

fn sample_glyph(
    id: &str,
    bytes: Vec<u8>,
    replacement_range: Option<std::ops::Range<usize>>,
) -> AdaptiveGlyph {
    AdaptiveGlyph {
        content_identifier: id.to_owned(),
        content_description: "party cat".to_owned(),
        image_bytes: bytes,
        replacement_range,
    }
}

fn glyph_edit(glyph: AdaptiveGlyph, expected_window: Option<(usize, usize, u64)>) -> KeyboardEdit {
    KeyboardEdit::AdaptiveGlyph {
        glyph: Box::new(glyph),
        expected_window,
    }
}

fn window_of(offset: usize, text: &str) -> Option<(usize, usize, u64)> {
    Some((offset, text.len(), TextEdit::hash_bytes(text.as_bytes())))
}

#[test]
fn adaptive_glyph_cap_and_debug_summary() {
    assert_eq!(AdaptiveGlyph::MAX_IMAGE_BYTES, 16 * 1024 * 1024);
    assert_eq!(MAX_ADAPTIVE_GLYPH_BYTES, AdaptiveGlyph::MAX_IMAGE_BYTES);
    assert!(MAX_ADAPTIVE_GLYPH_BYTES <= crate::clipboard::MAX_IMAGE_BYTES);

    assert!(!is_valid_image_byte_len(0));
    assert!(is_valid_image_byte_len(1));
    assert!(is_valid_image_byte_len(MAX_ADAPTIVE_GLYPH_BYTES));
    assert!(!is_valid_image_byte_len(MAX_ADAPTIVE_GLYPH_BYTES + 1));

    let glyph = sample_glyph("glyph-1", vec![0xAB; 512], Some(2..4));
    let dbg = format!("{glyph:?}");
    assert!(
        dbg.contains("glyph-1"),
        "debug must include content_identifier: {dbg}"
    );
    assert!(
        dbg.contains("party cat"),
        "debug must include content_description: {dbg}"
    );
    assert!(
        dbg.contains("image_bytes_len: 512"),
        "debug must report byte length: {dbg}"
    );
    assert!(
        !dbg.contains("171, 171, 171"),
        "debug must not dump raw bytes: {dbg}"
    );
}

#[test]
fn el_and_node_hot_struct_sizes_stay_pinned() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(
            std::mem::size_of::<El>(),
            160,
            "El must remain strictly 160 bytes"
        );
        assert!(std::mem::size_of::<Node>() <= 104,
            "Node must remain <= 104 bytes"
        );
    }
    assert!(std::mem::size_of::<El>() <= 160);
    assert!(std::mem::size_of::<Node>() <= 104);
}

#[test]
fn traits_default_off_and_clamp_secure_and_app_targets() {
    for mode in ALL_MODES {
        for single_line in [false, true] {
            if let Some(plain) = TextTraits::from_field(mode, single_line, false, false, None, None)
            {
                assert!(!plain.supports_adaptive_image_glyph);
                assert!(!plain.adaptive_image_glyph_enabled());
                let enabled = plain.with_adaptive_image_glyph(true);
                assert!(enabled.supports_adaptive_image_glyph);
                assert!(enabled.adaptive_image_glyph_enabled());
                let disabled = enabled.with_adaptive_image_glyph(false);
                assert!(!disabled.supports_adaptive_image_glyph);
                assert!(!disabled.adaptive_image_glyph_enabled());
            }
            if let Some(sec) = TextTraits::from_field(mode, single_line, true, false, None, None) {
                let attempted = sec.with_adaptive_image_glyph(true);
                assert!(!attempted.supports_adaptive_image_glyph);
                assert!(!attempted.adaptive_image_glyph_enabled());
            }
        }
    }
    for purpose in [
        ImePurpose::Normal,
        ImePurpose::Password,
        ImePurpose::Terminal,
    ] {
        let app = TextTraits::for_app(purpose);
        assert!(!app.supports_adaptive_image_glyph);
    }
    assert!(
        !TextTraits::for_app(ImePurpose::Password)
            .with_adaptive_image_glyph(true)
            .adaptive_image_glyph_enabled()
    );
}

#[test]
fn replacement_range_mapping_ns_not_found_and_split_surrogates() {
    // "a😀b" in UTF-16: 'a' = 0..1 (byte 0..1), '😀' = 1..3 (byte 1..5), 'b' = 3..4 (byte 5..6).
    let ime = ImeText {
        text: "a😀b".to_owned(),
        start: 10,
        selection: 0..0,
    };
    let doc = TextDoc::new(DocKind::PlainField, false, true, Some(&ime), None, false);

    // None / NSNotFound map to `ResolvedReplacement::None`.
    assert_eq!(
        map_replacement_ns_range(&doc, None),
        ResolvedReplacement::None
    );
    assert_eq!(
        map_replacement_ns_range(&doc, Some((NS_NOT_FOUND_USIZE, 0))),
        ResolvedReplacement::None
    );
    assert_eq!(
        map_replacement_ns_range(&doc, Some((NS_NOT_FOUND_USIZE, 4))),
        ResolvedReplacement::None
    );
    assert_eq!(
        map_replacement_range(&doc, NS_NOT_FOUND_USIZE, NS_NOT_FOUND_USIZE),
        ResolvedReplacement::None
    );

    // Valid UTF-16 boundaries translate to full-field UTF-8 byte offsets (shifted by `base_start`).
    assert_eq!(
        map_replacement_range(&doc, 0, 0),
        ResolvedReplacement::Range(10..10)
    );
    assert_eq!(
        map_replacement_range(&doc, 0, 1),
        ResolvedReplacement::Range(10..11)
    );
    assert_eq!(
        map_replacement_range(&doc, 1, 3),
        ResolvedReplacement::Range(11..15)
    );
    assert_eq!(
        map_replacement_range(&doc, 3, 4),
        ResolvedReplacement::Range(15..16)
    );
    assert_eq!(
        map_replacement_range(&doc, 0, 4),
        ResolvedReplacement::Range(10..16)
    );
    assert_eq!(
        map_replacement_range(&doc, 4, 4),
        ResolvedReplacement::Range(16..16)
    );
    assert_eq!(
        map_replacement_ns_range(&doc, Some((1, 2))),
        ResolvedReplacement::Range(11..15)
    );

    // Split surrogate pairs are rejected.
    for (s, e) in [(2, 2), (1, 2), (2, 3), (0, 2), (2, 4)] {
        assert_eq!(
            map_replacement_range(&doc, s, e),
            ResolvedReplacement::Invalid,
            "split surrogate ({s}, {e}) must be rejected"
        );
    }
    assert_eq!(
        map_replacement_ns_range(&doc, Some((1, 1))),
        ResolvedReplacement::Invalid
    );
    assert_eq!(
        map_replacement_ns_range(&doc, Some((2, 1))),
        ResolvedReplacement::Invalid
    );

    // Half-NSNotFound, inverted, out-of-bounds, and overflowing ranges are rejected.
    for (s, e) in [
        (NS_NOT_FOUND_USIZE, 0),
        (0, NS_NOT_FOUND_USIZE),
        (3, 1),
        (0, 5),
        (4, 5),
        (5, 5),
    ] {
        assert_eq!(
            map_replacement_range(&doc, s, e),
            ResolvedReplacement::Invalid
        );
    }
    assert_eq!(
        map_replacement_ns_range(&doc, Some((usize::MAX, 1))),
        ResolvedReplacement::Invalid
    );

    // Non-PlainField documents always reject range resolution.
    let secure = TextDoc::new(DocKind::SecureField, false, false, None, None, true);
    let app = TextDoc::new(DocKind::AppEditor, false, false, None, None, false);
    for other in [&secure, &app] {
        assert_eq!(
            map_replacement_range(other, 0, 0),
            ResolvedReplacement::Invalid
        );
        assert_eq!(
            map_replacement_ns_range(other, None),
            ResolvedReplacement::Invalid
        );
        assert_eq!(
            map_replacement_ns_range(other, Some((NS_NOT_FOUND_USIZE, 0))),
            ResolvedReplacement::Invalid
        );
    }
}

#[test]
fn prepare_edits_validates_kind_cap_range_and_composition() {
    let mut secure = TextDoc::new(DocKind::SecureField, false, false, None, None, false);
    assert!(
        prepare_adaptive_glyph_edits(&mut secure, "id".into(), "alt".into(), vec![1, 2], None)
            .is_empty()
    );

    let mut app = TextDoc::new(DocKind::AppEditor, false, false, None, None, false);
    assert!(
        prepare_adaptive_glyph_edits(&mut app, "id".into(), "alt".into(), vec![1, 2], None)
            .is_empty()
    );

    let ime = ImeText {
        text: "a😀b".to_owned(),
        start: 0,
        selection: 0..0,
    };
    let mut doc = TextDoc::new(DocKind::PlainField, false, true, Some(&ime), None, false);

    // Empty and over-cap byte payloads are rejected.
    assert!(
        prepare_adaptive_glyph_edits(&mut doc, "id".into(), "alt".into(), Vec::new(), None)
            .is_empty()
    );
    let oversized = vec![0x55u8; MAX_ADAPTIVE_GLYPH_BYTES + 1];
    assert!(
        prepare_adaptive_glyph_edits(&mut doc, "id".into(), "alt".into(), oversized, None)
            .is_empty()
    );

    // Valid empty-range and emoji-spanning range.
    assert_eq!(
        prepare_adaptive_glyph_edits(
            &mut doc,
            "g1".into(),
            "party cat".into(),
            vec![1, 2, 3],
            None
        ),
        vec![glyph_edit(sample_glyph("g1", vec![1, 2, 3], None), None)]
    );
    assert_eq!(
        prepare_adaptive_glyph_edits(
            &mut doc,
            "g2".into(),
            "party cat".into(),
            vec![4],
            Some((1, 3))
        ),
        vec![glyph_edit(
            sample_glyph("g2", vec![4], Some(1..5)),
            window_of(0, "a😀b")
        )]
    );

    // Active composition: invalid split surrogate leaves composition intact; valid range commits first.
    let _ = doc.set_selected_range(4, 4);
    let _ = doc.set_marked_text("に", (1, 0));
    assert!(doc.is_composing());
    assert!(
        prepare_adaptive_glyph_edits(&mut doc, "g3".into(), "alt".into(), vec![9], Some((1, 2)))
            .is_empty()
    );
    assert!(
        doc.is_composing(),
        "rejected glyph must not disturb active composition"
    );

    let edits = prepare_adaptive_glyph_edits(
        &mut doc,
        "g4".into(),
        "party cat".into(),
        vec![7],
        Some((4, 5)),
    );
    assert!(!doc.is_composing());
    assert_eq!(
        edits,
        vec![
            KeyboardEdit::FinishComposition,
            glyph_edit(
                sample_glyph("g4", vec![7], Some(6..9)),
                window_of(0, "a😀bに"),
            ),
        ]
    );
}

struct GlyphForm {
    plain: TextEdit,
    rich: TextEdit,
    enable_glyph: bool,
    max_len: Option<usize>,
    wrap_secure: bool,
    pw_before: TextEdit,
    pw_after: TextEdit,
    pw_model: TextEdit,
    nested_secure: TextEdit,
    received: Vec<AdaptiveGlyph>,
}

fn glyph_view(s: &GlyphForm, _: &mut Cx<GlyphForm>) -> El {
    let style = TextStyle::new(16.0, 400.0);
    let mut rich_field = text_input(&s.rich, style)
        .key("rich")
        .size(260.0, 40.0)
        .on_edit(|st: &mut GlyphForm| &mut st.rich);
    if let Some(limit) = s.max_len {
        rich_field = rich_field.max_len(limit);
    }
    if s.enable_glyph {
        rich_field = rich_field.on_adaptive_glyph(|st: &mut GlyphForm, glyph, _| {
            if let Some(range) = &glyph.replacement_range
                && range.end <= st.rich.text.len()
                && st.rich.text.is_char_boundary(range.start)
                && st.rich.text.is_char_boundary(range.end)
            {
                st.rich.set_selection(range.start, range.end);
            }
            let id = glyph.content_identifier.clone();
            let alt = glyph.content_description.clone();
            st.received.push(glyph);
            st.rich.insert_pill(id, &alt);
        });
    }
    let mut rich_wrap = col().key("rich_wrap").size(260.0, 40.0);
    if s.wrap_secure {
        rich_wrap = rich_wrap.secure();
    }
    col()
        .size(320.0, 400.0)
        .child(
            el().key("bare")
                .size(20.0, 20.0)
                .on_adaptive_glyph(|st: &mut GlyphForm, g, _| {
                    st.received.push(g);
                }),
        )
        .child(
            text_input(&s.plain, style)
                .key("plain")
                .size(260.0, 40.0)
                .on_edit(|st: &mut GlyphForm| &mut st.plain),
        )
        .child(rich_wrap.child(rich_field))
        .child(
            text_input(&s.pw_before, style)
                .key("pw_before")
                .size(260.0, 40.0)
                .on_adaptive_glyph(|st: &mut GlyphForm, g, _| st.received.push(g))
                .secure()
                .on_edit(|st: &mut GlyphForm| &mut st.pw_before),
        )
        .child(
            text_input(&s.pw_after, style)
                .key("pw_after")
                .size(260.0, 40.0)
                .secure()
                .on_adaptive_glyph(|st: &mut GlyphForm, g, _| st.received.push(g))
                .on_edit(|st: &mut GlyphForm| &mut st.pw_after),
        )
        .child(
            text_input(&s.pw_model, style)
                .key("pw_model")
                .size(260.0, 40.0)
                .on_adaptive_glyph(|st: &mut GlyphForm, g, _| st.received.push(g))
                .on_edit(|st: &mut GlyphForm| &mut st.pw_model),
        )
        .child(
            col().secure().size(260.0, 40.0).child(
                text_input(&s.nested_secure, style)
                    .key("nested_secure")
                    .size(260.0, 40.0)
                    .on_adaptive_glyph(|st: &mut GlyphForm, g, _| st.received.push(g))
                    .on_edit(|st: &mut GlyphForm| &mut st.nested_secure),
            ),
        )
}

fn new_runtime() -> Runtime<GlyphForm> {
    let mut rt = Runtime::new(
        GlyphForm {
            plain: TextEdit::new("plain"),
            rich: TextEdit::new("hi there").rich(),
            enable_glyph: true,
            max_len: None,
            wrap_secure: false,
            pw_before: TextEdit::default(),
            pw_after: TextEdit::default(),
            pw_model: TextEdit::new("secret").secure(),
            nested_secure: TextEdit::default(),
            received: Vec::new(),
        },
        glyph_view,
        (320.0, 400.0),
        Env::new(true, 3.0),
    );
    rt.window_focus(true);
    rt.frame(0.0);
    rt
}

fn tap(rt: &mut Runtime<GlyphForm>, id: u64, key: &str, t: f64) {
    let (x, y) = rt.find(key).unwrap();
    rt.touch(id, TouchPhase::Started, x, y, t);
    rt.frame(1.0 / 60.0);
    rt.touch(id, TouchPhase::Ended, x, y, t + 0.04);
    rt.frame(1.0 / 60.0);
}

#[test]
fn input_spec_preserves_handler_clamps_secure_and_resets_for_pool() {
    let rt = new_runtime();
    let find_input = |key: &str| {
        rt.tree
            .iter_nodes()
            .find(|n| n.key.as_deref() == Some(key))
            .unwrap()
            .input
            .as_deref()
    };
    assert!(find_input("bare").is_none());
    assert!(!find_input("plain").unwrap().accepts_adaptive_glyph());

    let rich = find_input("rich").unwrap();
    assert!(rich.adaptive_glyph.is_some());
    assert!(rich.accepts_adaptive_glyph());

    let plain_clone = rich.clone_for_flatten(false);
    assert!(plain_clone.accepts_adaptive_glyph());
    let sec_clone = rich.clone_for_flatten(true);
    assert!(sec_clone.adaptive_glyph.is_none());
    assert!(!sec_clone.accepts_adaptive_glyph());

    let mut fresh = crate::el::InputSpec::new(
        TextEdit::new("scratch"),
        crate::el::input::InputModelFlags::default(),
    );
    fresh.adaptive_glyph = rich.adaptive_glyph.clone();
    assert!(fresh.reset_for_pool());
    assert!(fresh.adaptive_glyph.is_none());

    for key in ["pw_before", "pw_after", "pw_model"] {
        let spec = find_input(key).unwrap();
        assert!(
            spec.adaptive_glyph.is_none(),
            "{key} must drop adaptive_glyph"
        );
        assert!(!spec.accepts_adaptive_glyph());
    }
}

#[test]
fn runtime_session_supports_delivery_toggle_composition_and_secure_guards() {
    let mut rt = new_runtime();
    let mut mgr = SessionManager::default();

    // 1. Plain field without `on_adaptive_glyph` disables `supportsAdaptiveImageGlyph`.
    tap(&mut rt, 1, "plain", 0.0);
    assert!(!rt.core().focused_editable_accepts_adaptive_glyph());
    let out_plain = mgr.sync(sample_runtime(rt.core_mut()));
    assert!(matches!(
        out_plain.effects.as_slice(),
        [SessionEffect::OpenResponder { traits, .. }] if !traits.supports_adaptive_image_glyph
    ));

    // 2. Rich field with `on_adaptive_glyph` enables it and receives payload + pill insertion.
    tap(&mut rt, 2, "rich", 0.1);
    assert!(rt.core().focused_editable_accepts_adaptive_glyph());
    let out_rich = mgr.sync(sample_runtime(rt.core_mut()));
    assert!(out_rich.effects.iter().any(|e| matches!(
        e,
        SessionEffect::OpenResponder { traits, .. } if traits.supports_adaptive_image_glyph
    )));
    let id = mgr.active().unwrap().id;
    let outcome = mgr
        .mutate(id, |d| {
            prepare_adaptive_glyph_edits(
                d,
                "gen-1".into(),
                "party cat".into(),
                vec![0x89, 0x50],
                Some((3, 8)),
            )
        })
        .unwrap();
    let rich_target = outcome.target.clone();
    for edit in outcome.edits {
        rt.core_mut().queue_keyboard_edit(rich_target.clone(), edit);
    }
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.received.len(), 1);
    assert_eq!(rt.state.received[0].content_identifier, "gen-1");
    assert_eq!(rt.state.received[0].image_bytes, vec![0x89, 0x50]);
    assert_eq!(rt.state.received[0].replacement_range, Some(3..8));
    assert_eq!(rt.state.rich.text, "hi party cat");
    assert!(rt.state.rich.pills().any(|(_, pill_id)| pill_id == "gen-1"));

    // 3. Runtime-level byte-cap defense rejects oversized glyph even if queued directly.
    let huge = sample_glyph("huge", vec![0u8; MAX_ADAPTIVE_GLYPH_BYTES + 1], None);
    rt.core_mut()
        .queue_keyboard_edit(rich_target.clone(), glyph_edit(huge, None));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.received.len(), 1);

    // 4. Removing `on_adaptive_glyph` during composition disables immediately without ReloadTraits.
    let _ = mgr.sync(sample_runtime(rt.core_mut()));
    let comp = mgr.mutate(id, |d| d.set_marked_text("に", (1, 0))).unwrap();
    for edit in comp.edits {
        rt.core_mut().queue_keyboard_edit(comp.target.clone(), edit);
    }
    rt.frame(1.0 / 60.0);
    let _ = mgr.sync(sample_runtime(rt.core_mut()));
    assert!(mgr.active().unwrap().doc.is_composing());

    rt.update(|s, _| s.enable_glyph = false);
    rt.frame(1.0 / 60.0);
    let opt_out = mgr.sync(sample_runtime(rt.core_mut()));
    assert!(
        opt_out
            .effects
            .contains(&SessionEffect::DisableAdaptiveImageGlyph { id })
    );
    assert!(
        !opt_out
            .effects
            .iter()
            .any(|e| matches!(e, SessionEffect::ReloadTraits { .. }))
    );
    assert!(!mgr.active().unwrap().traits.supports_adaptive_image_glyph);

    // Re-enabling during composition defers until `unmark_text`.
    rt.update(|s, _| s.enable_glyph = true);
    rt.frame(1.0 / 60.0);
    let _ = mgr.sync(sample_runtime(rt.core_mut()));
    assert!(!mgr.active().unwrap().traits.supports_adaptive_image_glyph);
    let done = mgr.mutate(id, |d| d.unmark_text()).unwrap();
    assert!(matches!(
        done.reload_traits,
        Some((sid, traits)) if sid == id && traits.supports_adaptive_image_glyph
    ));
    for edit in done.edits {
        rt.core_mut().queue_keyboard_edit(done.target.clone(), edit);
    }
    rt.frame(1.0 / 60.0);
    let _ = mgr.sync(sample_runtime(rt.core_mut()));
    assert!(mgr.active().unwrap().traits.supports_adaptive_image_glyph);

    // 5. Removing `on_adaptive_glyph` while idle emits `ReloadTraits`.
    rt.update(|s, _| s.enable_glyph = false);
    rt.frame(1.0 / 60.0);
    let idle_off = mgr.sync(sample_runtime(rt.core_mut()));
    assert!(idle_off.effects.iter().any(|e| matches!(
        e,
        SessionEffect::ReloadTraits { id: sid, traits }
            if *sid == id && !traits.supports_adaptive_image_glyph
    )));

    // 6. Wrapping ancestor in `El::secure()` rotates to `SecureField` and blocks delivery.
    rt.update(|s, _| s.enable_glyph = true);
    rt.frame(1.0 / 60.0);
    let _ = mgr.sync(sample_runtime(rt.core_mut()));
    rt.update(|s, _| s.wrap_secure = true);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().focused_ime_is_secure());
    assert!(!rt.core().focused_editable_accepts_adaptive_glyph());
    let sec_out = mgr.sync(sample_runtime(rt.core_mut()));
    let sec_active = mgr.active().unwrap();
    assert_ne!(sec_active.id, id);
    assert!(sec_active.traits.secure_text_entry);
    assert!(!sec_active.traits.supports_adaptive_image_glyph);
    assert_eq!(sec_active.doc.kind(), DocKind::SecureField);
    assert!(sec_out.effects.iter().any(|e| matches!(
        e,
        SessionEffect::OpenResponder { traits, .. }
            if traits.secure_text_entry && !traits.supports_adaptive_image_glyph
    )));
    let cur_target = sec_active.target.clone();
    rt.core_mut().queue_keyboard_edit(
        cur_target,
        glyph_edit(sample_glyph("blocked", vec![1], None), None),
    );
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.received.len(), 1);

    // 7. Nested secure & directly secure fields never enable adaptive glyphs or receive them.
    for (idx, key) in ["nested_secure", "pw_before", "pw_after", "pw_model"]
        .into_iter()
        .enumerate()
    {
        tap(&mut rt, 10 + idx as u64, key, 1.0 + idx as f64 * 0.1);
        assert!(
            !rt.core().focused_editable_accepts_adaptive_glyph(),
            "{key} must reject adaptive glyphs"
        );
        let _ = mgr.sync(sample_runtime(rt.core_mut()));
        let active = mgr.active().unwrap();
        assert!(active.traits.secure_text_entry);
        assert!(!active.traits.supports_adaptive_image_glyph);
        rt.core_mut().queue_keyboard_edit(
            active.target.clone(),
            glyph_edit(sample_glyph("blocked", vec![1], None), None),
        );
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.received.len(), 1);

    // 8. Stale `rich_target` after focus changed is rejected.
    rt.core_mut().queue_keyboard_edit(
        rich_target,
        glyph_edit(sample_glyph("stale", vec![1], None), None),
    );
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.received.len(), 1);
}

#[test]
fn stale_replacement_range_dropped_when_commit_or_text_diverges() {
    let mut rt = new_runtime();
    let mut mgr = SessionManager::default();
    tap(&mut rt, 1, "rich", 0.0);
    let _ = mgr.sync(sample_runtime(rt.core_mut()));

    let reset = |rt: &mut Runtime<GlyphForm>,
                 mgr: &mut SessionManager,
                 text: &str,
                 caret: usize,
                 max_len: Option<usize>| {
        rt.update(|s, _| {
            let mut ed = TextEdit::new(text).rich();
            ed.focused = true;
            ed.set_selection(caret, caret);
            s.rich = ed;
            s.max_len = max_len;
            s.received.clear();
        });
        rt.frame(1.0 / 60.0);
        let _ = mgr.sync(sample_runtime(rt.core_mut()));
        mgr.active().unwrap().id
    };

    // 1. max_len(2) rejects marked "x" at 1..2 in "ab"; stale 1..2 must not overwrite "b".
    let id = reset(&mut rt, &mut mgr, "ab", 1, Some(2));
    let mark = mgr.mutate(id, |d| d.set_marked_text("x", (1, 0))).unwrap();
    for edit in mark.edits {
        rt.core_mut().queue_keyboard_edit(mark.target.clone(), edit);
    }
    rt.frame(1.0 / 60.0);
    let _ = mgr.sync(sample_runtime(rt.core_mut()));
    assert_eq!(mgr.active().unwrap().doc.text(), "axb");
    assert!(rt.state.rich.is_composing());
    assert_eq!(rt.state.rich.text, "ab");

    let dropped = mgr
        .mutate(id, |d| {
            prepare_adaptive_glyph_edits(
                d,
                "gen-drop".into(),
                "cat".into(),
                vec![1, 2],
                Some((1, 2)),
            )
        })
        .unwrap();
    for edit in dropped.edits {
        rt.core_mut()
            .queue_keyboard_edit(dropped.target.clone(), edit);
    }
    rt.frame(1.0 / 60.0);
    assert!(rt.state.received.is_empty());
    assert_eq!(rt.state.rich.text, "ab");
    assert!(!rt.state.rich.is_composing());

    // 2. Accepted composition ("ab" + marked "x" -> "axb") delivers replacement_range 1..2.
    let id = reset(&mut rt, &mut mgr, "ab", 1, None);
    let mark = mgr.mutate(id, |d| d.set_marked_text("x", (1, 0))).unwrap();
    for edit in mark.edits {
        rt.core_mut().queue_keyboard_edit(mark.target.clone(), edit);
    }
    rt.frame(1.0 / 60.0);
    let _ = mgr.sync(sample_runtime(rt.core_mut()));
    let accepted = mgr
        .mutate(id, |d| {
            prepare_adaptive_glyph_edits(d, "gen-ok".into(), "cat".into(), vec![3, 4], Some((1, 2)))
        })
        .unwrap();
    for edit in accepted.edits {
        rt.core_mut()
            .queue_keyboard_edit(accepted.target.clone(), edit);
    }
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.received.len(), 1);
    assert_eq!(rt.state.received[0].content_identifier, "gen-ok");
    assert_eq!(rt.state.received[0].replacement_range, Some(1..2));
    assert_eq!(rt.state.rich.text, "acatb");
    assert!(!rt.state.rich.is_composing());

    // 3. No replacement_range (None) is still delivered cleanly after composition (accepted or cut).
    for (limit, glyph_id) in [(Some(2), "gen-none-cut"), (None, "gen-none-ok")] {
        let id = reset(&mut rt, &mut mgr, "ab", 1, limit);
        let mark = mgr.mutate(id, |d| d.set_marked_text("x", (1, 0))).unwrap();
        for edit in mark.edits {
            rt.core_mut().queue_keyboard_edit(mark.target.clone(), edit);
        }
        rt.frame(1.0 / 60.0);
        let _ = mgr.sync(sample_runtime(rt.core_mut()));
        let none_range = mgr
            .mutate(id, |d| {
                prepare_adaptive_glyph_edits(d, glyph_id.into(), "cat".into(), vec![5], None)
            })
            .unwrap();
        for edit in none_range.edits {
            rt.core_mut()
                .queue_keyboard_edit(none_range.target.clone(), edit);
        }
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.received.len(), 1, "{glyph_id}");
        assert_eq!(rt.state.received[0].content_identifier, glyph_id);
        assert_eq!(rt.state.received[0].replacement_range, None);
        assert!(!rt.state.rich.is_composing());
    }

    // 4. Same-length text divergence ("axb" -> "ayb") is rejected by window hash mismatch.
    let id = reset(&mut rt, &mut mgr, "axb", 1, None);
    let same_len = mgr
        .mutate(id, |d| {
            prepare_adaptive_glyph_edits(
                d,
                "gen-same-len".into(),
                "cat".into(),
                vec![6],
                Some((1, 2)),
            )
        })
        .unwrap();
    for edit in same_len.edits {
        rt.core_mut()
            .queue_keyboard_edit(same_len.target.clone(), edit);
    }
    rt.update(|s, _| {
        let mut ed = TextEdit::new("ayb").rich();
        ed.focused = true;
        s.rich = ed;
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.received.is_empty());
    assert_eq!(rt.state.rich.text, "ayb");

    // 5. Windowed multi-line field matches at base_start; out-of-window / mid-char ranges drop.
    let id = reset(&mut rt, &mut mgr, "first\nab\nlast", 7, None);
    let active = mgr.active().unwrap();
    assert_eq!(active.doc.base_start(), 6);
    let target = active.target.clone();
    let mark = mgr.mutate(id, |d| d.set_marked_text("x", (1, 0))).unwrap();
    for edit in mark.edits {
        rt.core_mut().queue_keyboard_edit(mark.target.clone(), edit);
    }
    rt.frame(1.0 / 60.0);
    let _ = mgr.sync(sample_runtime(rt.core_mut()));
    let win_ok = mgr
        .mutate(id, |d| {
            prepare_adaptive_glyph_edits(d, "gen-win".into(), "cat".into(), vec![7], Some((1, 2)))
        })
        .unwrap();
    for edit in win_ok.edits {
        rt.core_mut()
            .queue_keyboard_edit(win_ok.target.clone(), edit);
    }
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.received.len(), 1);
    assert_eq!(rt.state.received[0].replacement_range, Some(7..8));
    assert_eq!(rt.state.rich.text, "first\nacatb\nlast");

    rt.update(|s, _| s.received.clear());
    rt.core_mut().queue_keyboard_edit(
        target.clone(),
        glyph_edit(
            sample_glyph("gen-oow", vec![8], Some(0..1)),
            window_of(6, "acatb"),
        ),
    );
    rt.core_mut().queue_keyboard_edit(
        target,
        glyph_edit(
            sample_glyph("gen-ovf", vec![8], Some(0..0)),
            Some((usize::MAX, 1, 0)),
        ),
    );
    rt.frame(1.0 / 60.0);
    assert!(rt.state.received.is_empty());

    let _ = reset(&mut rt, &mut mgr, "a😀b", 0, None);
    let target = mgr.active().unwrap().target.clone();
    rt.core_mut().queue_keyboard_edit(
        target,
        glyph_edit(sample_glyph("gen-utf8", vec![9], Some(1..2)), None),
    );
    rt.frame(1.0 / 60.0);
    assert!(rt.state.received.is_empty());
}

#[test]
fn objc_bridge_runtime_probes_adaptive_glyph_selectors() {
    let bridge = include_str!("adaptive_glyph.rs");
    for needle in [
        "sel!(supportsAdaptiveImageGlyph)",
        "sel!(insertAdaptiveImageGlyph:replacementRange:)",
        "c\"B@:\"",
        "c\"v@:@@\"",
        "lookup_class(c\"NSAdaptiveImageGlyph\")",
        "sel!(imageContent)",
        "sel!(contentIdentifier)",
        "sel!(contentDescription)",
    ] {
        assert!(
            bridge.contains(needle),
            "adaptive_glyph.rs must contain {needle}"
        );
    }
    assert!(
        !bridge.contains("class!(NSAdaptiveImageGlyph)"),
        "must not hard-link NSAdaptiveImageGlyph on iOS 15.0 deployment target"
    );

    let input = include_str!("input.rs");
    assert!(
        input.contains("adaptive_glyph::register_methods(builder)"),
        "input.rs must register adaptive glyph methods on RuneTextInput"
    );
}
