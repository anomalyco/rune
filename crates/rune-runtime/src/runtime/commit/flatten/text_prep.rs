//! Text preparation for `flatten_node`: live-text conflicts, secure-text scrubbing, direction
//! and shaping keys, and the measure key a text leaf is cached under.
use super::*;

#[inline(never)]
fn live_text_conflict(t: &TextSpec, input: Option<&InputSpec>) -> Option<&'static str> {
    if input.is_some() {
        Some("it is an editable text field")
    } else if t.redacted {
        Some("it is marked `.secure()`")
    } else if t.cold.positioned.is_some() {
        Some("it is a `positioned_text` element")
    } else if !t.spans.is_empty() {
        Some("it has rich `.spans(..)`")
    } else if t.reveal >= 0.0 {
        Some("it has streaming `.reveal(..)`")
    } else if t.cold.advance_in.is_some() {
        Some("it uses `.advance_in(..)`")
    } else if !t.cold.links.is_empty() {
        Some("it has inline `.link(..)` spans")
    } else if !t.cold.helps.is_empty() {
        Some("it has `.text_help(..)` ranges")
    } else if !t.cold.span_hovers.is_empty() {
        Some("it has `.span_hover(..)` ranges")
    } else if !t.cold.pills.is_empty() {
        Some("it has inline `.pill(..)` chips")
    } else if !t.cold.isolates_slice().is_empty() {
        Some("it has bidi `.isolate(..)` ranges")
    } else if !t.cold.rings.is_empty() {
        Some("it has span border rings")
    } else if !t.cold.strikes.is_empty() {
        Some("it has `.strike(..)` ranges")
    } else if !t.cold.double_strikes.is_empty() {
        Some("it has `.double_strike(..)` ranges")
    } else if !t.cold.double_underlines.is_empty() {
        Some("it has `.double_underline(..)` ranges")
    } else if !t.cold.overlines.is_empty() {
        Some("it has `.overline(..)` ranges")
    } else if !t.cold.text_decorations.is_empty() {
        Some("it has `.text_decoration(..)` ranges")
    } else if !t.cold.span_boxes.is_empty() {
        Some("it has `.span_box(..)` ranges")
    } else if !t.cold.no_wrap_ranges.is_empty() {
        Some("it has `.no_wrap_range(..)` ranges")
    } else if !t.cold.case_ranges.is_empty() {
        Some("it has `.text_case_range(..)` ranges")
    } else if !t.cold.text_stroke_ranges.is_empty() {
        Some("it has `.text_stroke_range(..)` ranges")
    } else if !t.cold.text_shadow_ranges.is_empty() {
        Some("it has `.text_shadow_range(..)` ranges")
    } else if !t.cold.concealed.is_empty() {
        Some("it has `.conceal(..)` ranges")
    } else if !t.cold.replacements.is_empty() {
        Some("it has `.replace_range(..)` ranges")
    } else if !t.cold.span_styles.is_empty() {
        Some("it has `.span_family(..)` or `.span_features(..)` ranges")
    } else if !t.cold.highlights.is_empty() {
        Some("it has `.text_highlight(..)` ranges")
    } else if !t.cold.line_fills.is_empty() {
        Some("it has `.line_fills(..)`")
    } else if !t.cold.blocks.is_empty() {
        Some("it has rich paragraph blocks")
    } else if !t.cold.soft_breaks.is_empty() {
        Some("it has soft line breaks")
    } else if !t.cold.uncopied.is_empty() {
        Some("it has `.uncopied(..)` ranges")
    } else if !t.cold.a11y_replacements.is_empty() {
        Some("it has `.a11y_replace(..)` or `.a11y_exclude(..)` ranges")
    } else if t.cold.trailing_last_line.is_some() {
        Some("it has `.trailing_on_last_line(..)`")
    } else if t.cold.ellipsis_el.is_some() {
        Some("it has `.ellipsis_el(..)`")
    } else if !t.cold.line_widgets.is_empty() {
        Some("it has `.line_widget(..)`")
    } else if !t.cold.line_layouts.is_empty() {
        Some("it has `.line_layouts(..)`")
    } else if t.cold.text_columns.is_active() {
        Some("it has `.text_columns(..)`")
    } else if t.cold.text_path.is_some() {
        Some("it has `.text_path(..)`")
    } else {
        None
    }
}

#[cold]
#[inline(never)]
fn clear_live_text_conflict_cold(t: &mut crate::cold::SharedBox<TextSpec>, reason: &'static str) {
    #[cfg(debug_assertions)]
    crate::runtime::tooling_hooks::live_text_ignored(t.cold.live_source, reason);
    #[cfg(not(debug_assertions))]
    let _ = reason;
    t.cold.live = None;
    t.cold.live_reflow = false;
    #[cfg(debug_assertions)]
    {
        t.cold.live_source = None;
    }
}

#[cold]
#[inline(never)]
fn scrub_redacted_text_cold(t: &mut TextSpec, input: Option<&InputSpec>) {
    // Rich links carry URLs and can expose them through hover, copy and tree children.
    let keep_revealed_deco = input.is_none() && t.cold.secure_revealed;
    let keep_revealed_input = input.is_some_and(|inp| !crate::runtime::hooks::input_prep_flags(inp).is_masked);
    t.selectable = false;
    if let Some(cold) = t.cold.get_mut_if_some() {
        cold.text_indent = 0.0;
        cold.lang = None;
        cold.isolates = None;
        if cold.rare.get().is_some() {
            let (strikes, highlights) = if keep_revealed_deco {
                let rare = &mut *cold.rare;
                let strikes = rare
                    .extra
                    .get_mut_if_some()
                    .map_or_else(Vec::new, |e| std::mem::take(&mut e.strikes));
                (strikes, std::mem::take(&mut rare.highlights))
            } else {
                (Vec::new(), Vec::new())
            };
            let (span_styles, text_decorations) = if keep_revealed_input {
                let rare = &mut *cold.rare;
                let span_styles = std::mem::take(&mut rare.span_styles)
                    .into_iter()
                    .filter_map(|s| s.for_text_input())
                    .collect();
                let text_decorations = rare
                    .extra
                    .get_mut_if_some()
                    .map_or_else(Vec::new, |e| std::mem::take(&mut e.text_decorations));
                (span_styles, text_decorations)
            } else {
                (Vec::new(), Vec::new())
            };
            cold.clear_content_ranges(true);
            if let Some(rare) = cold.rare.get_mut_if_some() {
                rare.highlights = highlights;
                rare.span_styles = span_styles;
                if let Some(extra) = rare.extra.get_mut_if_some() {
                    extra.strikes = strikes;
                    extra.text_decorations = text_decorations;
                    extra.trailing_last_line = None;
                    extra.ellipsis_el = None;
                    extra.hanging_indent = crate::text::HangingIndent::None;
                    extra.line_layouts.clear();
                    extra.advance_in = None;
                    extra.live = None;
                    extra.live_reflow = false;
                    extra.copy_edit = None;
                }
            }
        }
    }
}

#[doc(hidden)] pub fn prepare_text(
    text: &mut Option<crate::cold::SharedBox<TextSpec>>,
    input: Option<&InputSpec>,
    old_text: Option<&TextSpec>,
    scale: f32,
    flow: Option<crate::el::Flow>,
    lang: Option<crate::text::Language>,
    in_secure: bool,
    defer_shape: bool,
) -> (Option<u64>, bool) {
    let Some(t) = text.as_mut() else {
        return (None, false);
    };
    if input.is_none() && !in_secure && lang.is_none() && !t.redacted && t.cold.get().is_none() {
        let dir = crate::el::step_text_dir(t.dir(), crate::el::TextDirEvent::Flatten(flow));
        // Fast path for plain text leaves inside previously `DEFERRED_OFFSCREEN` rows: canonicalize
        // direction in O(1), skip `key_shape_with` byte hashing, and force-dirty Taffy measurement
        // so entering the visible window always keys & measures cleanly while staying offscreen avoids
        // hashing tens of thousands of unseen rows.
        let has_projection = t.has_display_projection();
        if defer_shape && t.spans.is_empty() && !has_projection {
            if t.dir() != dir {
                t.set_dir(dir);
            }
            t.defer_shape_at_scale(scale.to_bits());
            return (Some(0), true);
        }
        if t.dir() != dir {
            t.set_dir_preserving_shape(dir);
            #[cfg(debug_assertions)]
            if let Some((scale_bits, key)) = t.shape() {
                debug_assert_eq!(key, t.fresh_shape_key_for(t.content_str(), f32::from_bits(scale_bits)));
            }
        }
        if has_projection {
            t.apply_case();
        }
        let scale_bits = scale.to_bits();
        if t.shape().is_none_or(|s| s.0 != scale_bits) {
            if t.spans.is_empty()
                && t.cold.get().is_none()
                && let Some(prev) = old_text
                && !prev.redacted
                && prev.spans.is_empty()
                && prev.cold.get().is_none()
                && let Some((prev_scale, prev_key)) = prev.shape()
                && prev_scale == scale_bits
                && TextSpec::style_ptr_eq(t, prev)
                && t.dir() == prev.dir()
                && t.wrap_anywhere() == prev.wrap_anywhere()
                && t.total_fit() == prev.total_fit()
                && t.content_eq(prev)
            {
                debug_assert_eq!(prev_key, t.fresh_shape_key_for(t.content_str(), scale));
                t.set_shape(Some((prev_scale, prev_key)));
            } else {
                t.key_shape_with(None, scale);
            }
        }
        return text_measure_key(Some(&**t), None, scale);
    }
    if input.is_none() && t.flags.has_sealed_isolates() && (in_secure || t.redacted) {
        t.strip_sealed_isolates();
    }
    if in_secure && !t.redacted {
        // Inherited `.secure()` container descendants keep their visual text on screen while
        // setting `redacted = true` so layout, elision, shape keys, and raster caches stay
        // isolated (`Keep::Secret`) and external measurers are bypassed.
        t.redacted = true;
        t.clear_shape();
        if let Some(inp) = input {
            crate::runtime::hooks::prepare_secure_input_text(t, inp);
        } else {
            t.cold.secure_revealed = true;
        }
    }
    let mut pending_dir = None;
    let dir = crate::el::step_text_dir(t.dir(), crate::el::TextDirEvent::Flatten(flow));
    // A field Ctrl+Shift set reads that way, every line of it — unless byte-order mode locks LTR.
    let dir = if dir == crate::el::TextDir::ByteOrder {
        dir
    } else {
        input.and_then(|i| crate::runtime::hooks::input_prep_flags(i).forced_dir).map_or(dir, crate::el::TextDir::Fixed)
    };
    if t.dir() != dir {
        if input.is_none()
            && (t.strong_count() > 1 || t.weak_count() > 0)
            && t.has_pending_isolates()
        {
            pending_dir = Some(dir);
        } else {
            t.set_dir_preserving_shape(dir);
            #[cfg(debug_assertions)]
            if input.is_none()
                && !t.redacted
                && t.cold.get().is_none_or(|c| c.isolates_slice().is_empty() && c.pills.is_empty())
                && let Some((scale_bits, key)) = t.shape()
            {
                debug_assert_eq!(key, t.fresh_shape_key_for(t.content_str(), f32::from_bits(scale_bits)));
            }
        }
    }
    let target_lang = if t.redacted { None } else { lang };
    if t.cold.get().and_then(|c| c.lang) != target_lang {
        t.cold.lang = target_lang;
        t.clear_shape();
    }
    if let Some(extra) = t.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.extra.get())
        && extra.live.is_some()
    {
        if let Some(reason) = live_text_conflict(t, input) {
            clear_live_text_conflict_cold(t, reason);
        }
        if let Some(live) = t
            .cold
            .get()
            .and_then(|c| c.rare.get())
            .and_then(|r| r.extra.get())
            .filter(|e| e.live_reflow)
            .and_then(|e| e.live.clone())
        {
            let cur = live.get();
            if t.source_text() != &*cur {
                t.replace_content(crate::el::TextStr::from(&*cur));
                t.remap_inline_boxes_for_live();
            }
        }
    }
    if t.redacted {
        scrub_redacted_text_cold(t, input);
    }
    if input.is_some_and(|i| crate::runtime::hooks::input_prep_flags(i).is_hidden_multiline) {
        // The fixed mask stays one line even in a field narrower than twelve bullets.
        if t.wrap { t.wrap = false; }
    } else if input.is_none() && t.redacted {
        t.set_case(None);
        if !t.cold.get().is_some_and(|c| c.secure_revealed) {
            t.conceal();
        }
    }
    if input.is_none() && t.has_text_path() {
        t.selectable = false;
        t.flags.set(crate::el::TextFlags::SELECTABLE_CURSOR, false);
        t.wrap = false;
        t.truncate = false;
        t.truncate_fade = false;
        t.max_lines = 0;
        t.by_line = false;
    }
    if let Some(cold) = t.cold.get() {
        let extra = cold.rare.get().and_then(|r| r.extra.get());
        if extra.is_some_and(|e| e.positioned.is_some()) {
            debug_assert!(pending_dir.is_none());
            return text_measure_key(Some(&**t), input, scale);
        }
        if input.is_none()
            && (pending_dir.is_some()
                || !cold.isolates_slice().is_empty()
                || extra.is_some_and(|e| !e.pills.is_empty()))
        {
            TextSpec::apply_isolates_shared(t, pending_dir.take());
        }
    }
    debug_assert!(pending_dir.is_none());
    if input.is_none()
        && (t.redacted
            || t.has_display_projection()
            || t.cold
                .get()
                .and_then(|c| c.rare.get())
                .and_then(|r| r.extra.get())
                .is_some_and(|e| !e.rings.is_empty()))
    {
        t.apply_case();
    }
    let scale_bits = scale.to_bits();
    if t.redacted || t.shape().is_none_or(|s| s.0 != scale_bits) {
        if input.is_none()
            && !t.redacted
            && lang.is_none()
            && t.spans.is_empty()
            && t.cold.get().is_none()
            && let Some(prev) = old_text
            && !prev.redacted
            && prev.spans.is_empty()
            && prev.cold.get().is_none()
            && let Some((prev_scale, prev_key)) = prev.shape()
            && prev_scale == scale_bits
            && TextSpec::style_ptr_eq(t, prev)
            && t.dir() == prev.dir()
            && t.wrap_anywhere() == prev.wrap_anywhere()
            && t.total_fit() == prev.total_fit()
            && t.content_eq(prev)
        {
            debug_assert_eq!(prev_key, t.fresh_shape_key_for(t.content_str(), scale));
            t.set_shape(Some((prev_scale, prev_key)));
        } else {
            t.key_shape_with(input, scale);
        }
    }
    text_measure_key(Some(&**t), input, scale)
}

#[doc(hidden)] pub fn text_measure_key(
    text: Option<&TextSpec>,
    input: Option<&InputSpec>,
    scale: f32,
) -> (Option<u64>, bool) {
    let Some(t) = text else {
        return (None, false);
    };
    let cold = t.cold.get();
    let extra = cold.and_then(|c| c.rare.get()).and_then(|r| r.extra.get());
    if let Some(pt) = extra.and_then(|e| e.positioned.as_ref()) {
        let secure_measure = t.redacted;
        let vb = pt.view_box_size().map_or(0u64, |[w, h]| {
            u64::from(w.to_bits()).wrapping_mul(0x517c_c1b7_2722_0a95) ^ u64::from(h.to_bits()).rotate_left(17)
        });
        let key = pt.id().wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ vb ^ 0x706f_7369_7469_6f6e;
        return (Some(if secure_measure { 0 } else { key }), secure_measure);
    }
    // Secure leaves remeasure without retaining a content-derived dictionary oracle.
    if t.redacted {
        return (Some(0), true);
    }
    let mut key = t.shape().map_or(0, |s| s.1)
        ^ u64::from(t.wrap)
        ^ (u64::from(t.truncate || t.truncate_fade) << 1)
        ^ ((t.max_lines as u64) << 2)
        ^ (u64::from(t.wrap_anywhere()) << 4)
        ^ (u64::from(t.greedy()) << 5)
        ^ (u64::from(t.by_line) << 6)
        ^ ((t.elide() as u64) << 7);
    let mut revealed = input.is_some_and(|i| crate::runtime::hooks::input_prep_flags(i).is_revealed);
    if let Some(c) = cold {
        revealed |= c.secure_revealed;
        key ^= match c.align_y {
            Align::Start => 0,
            Align::Center => 1u64 << 9,
            Align::End => 2u64 << 9,
        };
        if c.text_indent != 0.0 {
            key ^= u64::from(c.text_indent.to_bits()).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
        if let Some(e) = extra {
            key ^= match e.hanging_indent.hash_bits() {
                (0, 0) => 0,
                (tag, bits) => (u64::from(bits) | (u64::from(tag) << 32)).wrapping_mul(0x9e37_79b9_7f4a_7c15),
            } ^ e.advance_in.as_ref().map_or(0, |(run, at)| {
                run.hash.rotate_left(3) ^ (*at as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)
            }) ^ e.trailing_last_line.map_or(0, |tr| {
                0x7472_6169_6c69_6e67u64
                    ^ u64::from(tr.gap.to_bits()).wrapping_mul(0x517c_c1b7_2722_0a95)
                    ^ u64::from(tr.child).rotate_left(13)
            }) ^ e.ellipsis_el.map_or(0, |c| 0x656c_6c5f_656c_0002u64 ^ u64::from(c).rotate_left(17)) ^ if e.line_widgets.is_empty() { 0 } else { crate::text::mix_line_widgets(0, &e.line_widgets) }
                ^ if e.line_layouts.is_empty() { 0 } else { crate::text::mix_line_layouts(0, &e.line_layouts) }
                ^ e.text_wrap.map_or(0, |w| (w as u64 + 1).wrapping_mul(0x7477_7261_7000_0001))
                ^ e.text_path.as_deref().map_or(0, |tp| tp.hash_bits() ^ 0x7465_7874_7061_7468)
                ^ match e.text_columns.hash_bits() {
                    (1, 0, 0, 1, 1) => 0,
                    (count, gap_bits, tag, orphans, widows) => {
                        (u64::from(gap_bits) | (u64::from(count) << 32) | (u64::from(tag) << 48))
                            .wrapping_mul(0x9e37_79b9_7f4a_7c15)
                            ^ (u64::from(orphans) | (u64::from(widows) << 16))
                                .wrapping_mul(0x517c_c1b7_2722_0a95)
                            ^ 0x7465_7874_636f_6c73
                    }
                };
        }
    }
    if revealed {
        key ^= 1u64 << 3;
    }
    if let Some(inp) = input {
        key ^= crate::runtime::hooks::placeholder_measure_key(inp, t, scale).rotate_left(29);
    }
    (Some(key), false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cold::SharedBox;
    use crate::el::{Flow, TextDir, TextSpec, TextStr};

    #[test]
    fn prepare_text_preserves_shape_key_on_direction_change() {
        for &scale in &[1.0f32, 2.0] {
            for &flow in &[Flow::Ltr, Flow::Rtl] {
                let mut spec = TextSpec::new(TextStr::from_static("Verified invariant"));
                spec.key_shape(scale);
                let mut slot = Some(SharedBox::new(spec));
                prepare_text(&mut slot, None, None, scale, Some(flow), None, false, false);
                let prepared = slot.as_deref().unwrap();
                assert_eq!(prepared.dir(), TextDir::Fixed(flow));
                assert_eq!(
                    prepared.shape(),
                    Some((scale.to_bits(), prepared.fresh_shape_key_for("Verified invariant", scale))),
                );
            }
        }
    }

    #[test]
    fn prepare_text_keeps_sealed_explicit_dir_shared_and_matches_cold_parity() {
        for (dir, flow) in [(crate::Direction::Ltr, Flow::Ltr), (crate::Direction::Rtl, Flow::Rtl)] {
            let (built, _) =
                crate::memo::Built::new(crate::col().dir(dir).child(crate::text("sealed text")), 1.0, false, None);
            let cached = built.children.children[0].text.as_ref().unwrap();
            let mut slot = Some(cached.clone());
            assert_eq!(cached.strong_count(), 2);
            prepare_text(&mut slot, None, None, 1.0, Some(flow), None, false, false);
            assert_eq!(cached.strong_count(), 2, "explicit-dir sealed text must stay shared");
            assert!(SharedBox::ptr_eq(slot.as_ref().unwrap(), cached));
        }

        // Shared isolated text with an outer direction change matches unique in-place prep.
        let iso_spec = crate::text("run npm now").isolate(4..7, crate::Direction::Ltr).text.take().unwrap();
        let mut unique_slot = Some(SharedBox::new((*iso_spec).clone()));
        let mut shared_slot = Some(iso_spec.clone());
        let mk_u = prepare_text(&mut unique_slot, None, None, 1.0, Some(Flow::Rtl), None, false, false);
        let mk_s = prepare_text(&mut shared_slot, None, None, 1.0, Some(Flow::Rtl), None, false, false);
        assert_eq!(mk_s, mk_u);
        assert_eq!(shared_slot.as_deref().unwrap().content, unique_slot.as_deref().unwrap().content);
        assert_eq!(shared_slot.as_deref().unwrap().dir(), TextDir::Fixed(Flow::Rtl));
        assert_eq!(shared_slot.as_deref().unwrap().cold.uncopied, unique_slot.as_deref().unwrap().cold.uncopied);

        // `text_measure_key` and `prepare_text` match across unallocated vs default-allocated cold.
        assert_eq!(text_measure_key(None, None, 1.0), (None, false));
        let mut plain = TextSpec::new(TextStr::from_static("hello"));
        plain.set_case(Some(crate::TextCase::Uppercase));
        let mut alloc = plain.clone();
        alloc.cold.rare.extra.line_height_mode = crate::text::LineHeightMode::Relative;
        assert_eq!(text_measure_key(Some(&plain), None, 1.0), text_measure_key(Some(&alloc), None, 1.0));
        let mut s_plain = Some(SharedBox::new(plain));
        let mut s_alloc = Some(SharedBox::new(alloc));
        assert_eq!(
            prepare_text(&mut s_plain, None, None, 1.0, Some(Flow::Ltr), None, false, false),
            prepare_text(&mut s_alloc, None, None, 1.0, Some(Flow::Ltr), None, false, false),
        );
        assert_eq!(s_plain.as_deref().unwrap().content, "HELLO");
        assert_eq!(s_plain.as_deref().unwrap().shape(), s_alloc.as_deref().unwrap().shape());
    }

    #[test]
    fn prepare_text_keeps_sealed_isolates_shared_and_strips_on_inherited_secure() {
        let make = || {
            crate::el::rich("run npm now", vec![crate::text::Span::new(4, 7).bold()])
                .isolate(4..7, crate::Direction::Ltr)
        };
        let (built, _) =
            crate::memo::Built::new(crate::col().dir(crate::Direction::Ltr).child(make()), 1.0, false, None);
        let cached = built.children.children[0].text.as_ref().unwrap();
        let mut slot = Some(cached.clone());
        let mut fresh = make().text.take();
        let mk_sealed = prepare_text(&mut slot, None, None, 1.0, Some(Flow::Ltr), None, false, false);
        let mk_fresh = prepare_text(&mut fresh, None, None, 1.0, Some(Flow::Ltr), None, false, false);
        assert_eq!(mk_sealed, mk_fresh);
        assert_eq!(cached.strong_count(), 2, "sealed isolated text must stay shared with zero CoW");
        assert!(SharedBox::ptr_eq(slot.as_ref().unwrap(), cached));

        // Mounting a sealed isolated memo inside an inherited `.secure()` container strips the
        // sealed marks to match an unsealed sibling without mutating the cached `Built`.
        let mut sec_sealed = Some(cached.clone());
        let mut sec_fresh = make().text.take();
        prepare_text(&mut sec_sealed, None, None, 1.0, Some(Flow::Ltr), None, true, false);
        prepare_text(&mut sec_fresh, None, None, 1.0, Some(Flow::Ltr), None, true, false);
        let ss = sec_sealed.as_deref().unwrap();
        let sf = sec_fresh.as_deref().unwrap();
        assert_eq!(ss.content, "run npm now");
        assert_eq!(ss.content, sf.content);
        assert_eq!(ss.spans, sf.spans);
        assert!(ss.redacted && ss.cold.secure_revealed);
        assert!(ss.cold.get().is_none_or(|c| c.isolates.is_none()));
        assert!(sf.cold.get().is_none_or(|c| c.isolates.is_none()));
        assert!(!ss.flags.has_sealed_isolates());
        assert_eq!(cached.content, "run \u{2066}npm\u{2069} now");

        // Bug #2: post-seal `.text_case(Uppercase)` inside `.secure()` matches unmemoized.
        let (hi_built, _) =
            crate::memo::Built::new(crate::text("hi").isolate(0..2, crate::Direction::Ltr), 1.0, false, None);
        let mut cased_memo = hi_built.placeholder(None).text_case(crate::TextCase::Uppercase).text.take();
        let mut cased_raw =
            crate::text("hi").isolate(0..2, crate::Direction::Ltr).text_case(crate::TextCase::Uppercase).text.take();
        prepare_text(&mut cased_memo, None, None, 1.0, None, None, true, false);
        prepare_text(&mut cased_raw, None, None, 1.0, None, None, true, false);
        let cm = cased_memo.as_deref().unwrap();
        let cr = cased_raw.as_deref().unwrap();
        assert_eq!(cm.content, "hi");
        assert_eq!(cm.content, cr.content);
        assert_eq!(cm.case(), None);
        assert!(!cm.flags.has_sealed_isolates());
        assert_eq!(hi_built.root.text.as_deref().unwrap().content, "\u{2066}hi\u{2069}");

        // Bug #3: post-seal `.secure().revealed(true)` matches unmemoized and direct `redacted = true` strips.
        let mut rev_memo = hi_built.placeholder(None).secure().revealed(true).text.take();
        let mut rev_raw = crate::text("hi").isolate(0..2, crate::Direction::Ltr).secure().revealed(true).text.take();
        prepare_text(&mut rev_memo, None, None, 1.0, None, None, false, false);
        prepare_text(&mut rev_raw, None, None, 1.0, None, None, false, false);
        assert_eq!(rev_memo.as_deref().unwrap().content, rev_raw.as_deref().unwrap().content);
        assert!(!rev_memo.as_deref().unwrap().flags.has_sealed_isolates());

        let mut direct_red = hi_built.placeholder(None).text.take();
        direct_red.as_mut().unwrap().redacted = true;
        direct_red.as_mut().unwrap().cold.secure_revealed = true;
        prepare_text(&mut direct_red, None, None, 1.0, None, None, false, false);
        assert_eq!(direct_red.as_deref().unwrap().content, "hi");
        assert!(!direct_red.as_deref().unwrap().flags.has_sealed_isolates());
    }
}
