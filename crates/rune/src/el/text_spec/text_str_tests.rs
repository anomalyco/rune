use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use super::*;
use crate::el::text_spec::{SharedSpans, TextSpec};
use crate::tooling::test_alloc::{ReleaseCheck, allocs, watch_release};
use crate::{Color, Cx, El, Env, Runtime, Span, TextStyle, col, rich, rich_shared, text, text_static};

fn hash_val<T: Hash>(v: &T) -> u64 {
    let mut h = DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

#[test]
fn text_str_shared_spans_and_text_spec_sizes_stay_locked() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<TextStr>(), 24);
        assert_eq!(std::mem::size_of::<SharedSpans>(), 24);
        assert_eq!(std::mem::size_of::<TextSpec>(), 112);
    }
    #[cfg(target_pointer_width = "32")]
    {
        assert_eq!(std::mem::size_of::<TextStr>(), 12);
        assert_eq!(std::mem::size_of::<SharedSpans>(), 12);
    }
}

#[test]
fn static_inline_and_shared_text_allocate_zero_string_buffers() {
    // Direct TextStr conversions: zero heap allocations for short literals (<= 10 B across all
    // pointer widths), Static, and Rc<str>.
    let shared: Rc<str> = Rc::from("shared content that is well beyond inline capacity");
    let empty_rc: Rc<str> = Rc::from("");
    let before = allocs();
    let s_empty = TextStr::from("");
    let s_empty_rc = TextStr::from(Rc::clone(&empty_rc));
    let s_short = TextStr::from("Short lbl");
    let s_static = TextStr::from_static("a long static label that exceeds inline capacity easily");
    let s_shared = TextStr::from(Rc::clone(&shared));
    let s_shared_clone = s_shared.clone();
    let s_static_clone = s_static.clone();
    let s_short_clone = s_short.clone();
    assert_eq!(allocs() - before, 0, "TextStr Static/Inline/Shared construction and clone must allocate 0 bytes");

    assert!(s_empty.is_static() && s_empty.is_empty() && s_empty.capacity() == 0 && s_empty.heap_bytes() == 0);
    assert!(s_empty_rc.is_static() && s_empty_rc.is_empty() && s_empty_rc.as_shared().is_none());
    assert!(s_short.is_inline() && s_short == "Short lbl" && s_short.capacity() == 0 && s_short.heap_bytes() == 0);
    assert!(s_static.is_static() && s_static.capacity() == 0 && s_static.heap_bytes() == 0);
    assert!(s_shared.is_shared());
    assert!(Rc::ptr_eq(s_shared.as_shared().unwrap(), &shared));
    assert!(Rc::ptr_eq(s_shared_clone.as_shared().unwrap(), &shared));
    assert_eq!(s_static_clone, s_static);
    assert_eq!(s_short_clone, s_short);

    // `text("static")`, `text_static(...)`, and `text(rc_str)` allocate only the single
    // `SharedBox<TextSpec>` wrapper — zero heap allocations for the string bytes.
    let before = allocs();
    let el_short = text("static");
    assert_eq!(allocs() - before, 1, "text(\"static\") must allocate only SharedBox<TextSpec>");
    let spec_short = el_short.text.as_deref().unwrap();
    assert_eq!(spec_short.content, "static");
    assert_eq!(spec_short.content.capacity(), 0);
    assert_eq!(spec_short.content.heap_bytes(), 0);

    let before = allocs();
    let el_static = text_static("a very long static heading label exceeding twenty-two bytes");
    assert_eq!(allocs() - before, 1, "text_static(...) must allocate only SharedBox<TextSpec>");
    let spec_static = el_static.text.as_deref().unwrap();
    assert!(spec_static.content.is_static());
    assert_eq!(spec_static.content.capacity(), 0);
    assert_eq!(spec_static.content.heap_bytes(), 0);

    let before = allocs();
    let el_shared = text(Rc::clone(&shared));
    assert_eq!(allocs() - before, 1, "text(Rc<str>) must allocate only SharedBox<TextSpec>");
    let spec_shared = el_shared.text.as_deref().unwrap();
    assert!(Rc::ptr_eq(spec_shared.content.as_shared().unwrap(), &shared));

    // Cloning TextSpec with Static / Inline / Shared content performs zero allocations.
    let before = allocs();
    let cloned_short = spec_short.clone();
    let cloned_static = spec_static.clone();
    let cloned_shared = spec_shared.clone();
    assert_eq!(allocs() - before, 0, "cloning TextSpec with non-owned TextStr must allocate 0 bytes");
    assert_eq!(cloned_short.content, "static");
    assert_eq!(cloned_static.content, spec_static.content);
    assert!(Rc::ptr_eq(cloned_shared.content.as_shared().unwrap(), &shared));
}

#[test]
fn inline_cap_boundary_and_multibyte_utf8() {
    let at_cap = "a".repeat(INLINE_CAP);
    let over_cap = "a".repeat(INLINE_CAP + 1);

    let before = allocs();
    let s_at = TextStr::from(at_cap.as_str());
    assert_eq!(allocs() - before, 0, "exact INLINE_CAP slice must stay inline with 0 allocs");
    assert!(s_at.is_inline());
    assert_eq!(s_at.as_str(), at_cap);
    assert_eq!(s_at.capacity(), 0);
    assert_eq!(s_at.heap_bytes(), 0);

    let s_over = TextStr::from(over_cap.as_str());
    assert!(!s_over.is_inline());
    assert_eq!(s_over.as_str(), over_cap);
    assert_eq!(s_over.capacity(), INLINE_CAP + 1);
    assert_eq!(s_over.heap_bytes(), INLINE_CAP + 1);

    // Multibyte UTF-8 (`é` = 2 bytes) right at and just past INLINE_CAP.
    let utf8_at = "é".repeat(INLINE_CAP / 2);
    assert_eq!(utf8_at.len(), INLINE_CAP);
    let before = allocs();
    let u_at = TextStr::from(utf8_at.as_str());
    assert_eq!(allocs() - before, 0, "exact INLINE_CAP multibyte UTF-8 must stay inline");
    assert!(u_at.is_inline());
    assert_eq!(u_at.as_str(), utf8_at);

    let utf8_over = format!("{utf8_at}é");
    let u_over = TextStr::from(utf8_over.as_str());
    assert!(!u_over.is_inline());
    assert_eq!(u_over.as_str(), utf8_over);
    assert_eq!(u_over.capacity(), utf8_over.len());
}

#[test]
fn from_string_inlines_short_strings_with_zero_heap_allocs_and_wipes_released_buf() {
    // Exact-cap `String` at `INLINE_CAP` inlines without allocating and wipes the released buffer.
    let exact_at = "x".repeat(INLINE_CAP);
    assert_eq!(exact_at.capacity(), INLINE_CAP);
    let (ptr, cap) = (exact_at.as_ptr(), exact_at.capacity());
    let before = allocs();
    let (inlined, check) = watch_release(ptr, cap, || TextStr::from(exact_at));
    assert_eq!(allocs() - before, 0, "From<String> <= INLINE_CAP must allocate 0 heap bytes");
    assert_eq!(check, ReleaseCheck::Zeroed, "released short String buffer must be wiped");
    assert!(inlined.is_inline());
    assert_eq!(inlined.as_str(), "x".repeat(INLINE_CAP));
    assert_eq!(inlined.capacity(), 0);
    assert_eq!(inlined.heap_bytes(), 0);

    // Over-allocated short `String` (e.g. `format!`) inlines with 0 new heap allocations.
    let mut padded = String::with_capacity(64);
    padded.push_str("Row 42");
    let before = allocs();
    let padded_ts = TextStr::from(padded);
    assert_eq!(allocs() - before, 0, "over-allocated short String must inline with 0 new allocs");
    assert!(padded_ts.is_inline());
    assert_eq!(padded_ts.as_str(), "Row 42");
    assert_eq!(padded_ts.capacity(), 0);

    // Multibyte UTF-8 `String` right at `INLINE_CAP` stays inline; one char past spills to Owned.
    let utf8_at = "é".repeat(INLINE_CAP / 2);
    assert_eq!(utf8_at.len(), INLINE_CAP);
    let utf8_owned = utf8_at.clone();
    let before = allocs();
    let u_in = TextStr::from(utf8_owned);
    assert_eq!(allocs() - before, 0, "multibyte UTF-8 String at INLINE_CAP must inline with 0 allocs");
    assert!(u_in.is_inline());
    assert_eq!(u_in.as_str(), utf8_at);

    let over = "y".repeat(INLINE_CAP + 1);
    let s_over = TextStr::from(over.clone());
    assert!(!s_over.is_inline());
    assert_eq!(s_over.as_str(), over);
    assert_eq!(s_over.capacity(), INLINE_CAP + 1);
    assert_eq!(s_over.heap_bytes(), INLINE_CAP + 1);
}

#[test]
fn secure_zeroizes_inline_at_cap_and_truncated_string_spare_capacity() {
    // 1. Inline secret of exact length `INLINE_CAP` materializes onto the heap on `.secure()` and
    //    wipes cleanly on `set_content` and `drop`.
    let raw_secret = "s".repeat(INLINE_CAP);
    let mut label = text(raw_secret.as_str());
    assert!(label.text.as_deref().unwrap().content.is_inline());
    label = label.secure();
    assert!(!label.text.as_deref().unwrap().content.is_inline());
    let (ptr, len) = {
        let c = &label.text.as_deref().unwrap().content;
        (c.as_ptr(), c.len())
    };
    assert_eq!(len, INLINE_CAP);
    let (_, check) = watch_release(ptr, len, || {
        label.set_content("ok");
    });
    assert_eq!(check, ReleaseCheck::Zeroed, "materialized INLINE_CAP secret must be zeroed on replace");

    // 2. Direct `TextStr::wipe()` on an `Inline` value at `INLINE_CAP` resets cleanly to `EMPTY`.
    let mut inline_val = TextStr::from(raw_secret.as_str());
    assert!(inline_val.is_inline());
    inline_val.wipe();
    assert!(inline_val.is_static() && inline_val.is_empty());

    // 3. Truncated non-empty `String` spare capacity is zeroed when converted into `TextStr`.
    //    Short prefixes (`<= INLINE_CAP`) inline with 0 heap allocation; longer ones spill to `Owned`.
    let mut truncated = String::from("prefix-and-secret-spare-capacity-tail");
    truncated.truncate(6);
    let (t_ptr, t_cap) = (truncated.as_ptr(), truncated.capacity());
    let (ts, t_check) = watch_release(t_ptr, t_cap, || TextStr::from(truncated));
    assert_eq!(t_check, ReleaseCheck::Zeroed, "truncated String spare capacity must be zeroed on conversion");
    assert_eq!(ts.as_str(), "prefix");
    assert!(ts.is_inline());
    assert_eq!(ts.capacity(), 0);

    let mut long_truncated = format!("{}-secret-spare-capacity-tail", "p".repeat(INLINE_CAP + 2));
    long_truncated.truncate(INLINE_CAP + 2);
    let (lt_ptr, lt_cap) = (long_truncated.as_ptr(), long_truncated.capacity());
    let (lts, lt_check) = watch_release(lt_ptr, lt_cap, || TextStr::from(long_truncated));
    assert_eq!(lt_check, ReleaseCheck::Zeroed, "long truncated String spare capacity must be zeroed");
    assert!(!lts.is_inline());
    assert_eq!(lts.capacity(), INLINE_CAP + 2);

    // 4. Cleared empty `String` with non-zero spare capacity is also zeroed on `TextStr::from`.
    let mut cleared = String::from("cleared-secret-remaining-in-spare-buf");
    cleared.clear();
    let (c_ptr, c_cap) = (cleared.as_ptr(), cleared.capacity());
    assert!(c_cap > 0);
    let (cs, c_check) = watch_release(c_ptr, c_cap, || TextStr::from(cleared));
    assert_eq!(c_check, ReleaseCheck::Zeroed, "cleared String spare capacity must be zeroed on conversion");
    assert!(cs.is_static() && cs.is_empty() && cs.capacity() == 0);
}

#[test]
fn text_str_eq_hash_and_heap_accounting_are_consistent_across_variants() {
    let raw = "hello!";
    let v_static = TextStr::from_static(raw);
    let v_inline = TextStr::from(raw);
    let v_shared = TextStr::from(Rc::<str>::from(raw));
    let v_owned = TextStr::owned_from_str(raw);

    assert!(v_static.is_static());
    assert!(v_inline.is_inline());
    assert!(v_shared.is_shared());
    assert_eq!(v_owned.capacity(), raw.len());
    assert_eq!(v_owned.heap_bytes(), raw.len());

    // Unique Shared accounts for full len; sharing splits heap_bytes and drops unique capacity to 0.
    assert_eq!(v_shared.capacity(), raw.len());
    assert_eq!(v_shared.heap_bytes(), raw.len());
    let v_shared2 = v_shared.clone();
    assert_eq!(v_shared.capacity(), 0);
    assert_eq!(v_shared.heap_bytes(), raw.len() / 2);
    drop(v_shared2);

    assert_eq!(v_static, raw);
    assert_eq!(v_inline, raw);
    assert_eq!(v_shared, raw);
    assert_eq!(v_owned, raw);
    let all = [&v_static, &v_inline, &v_shared, &v_owned];
    let expected_hash = hash_val(&raw);
    for a in &all {
        assert_eq!(hash_val(*a), expected_hash);
        assert_eq!(a.as_str(), raw);
        assert_eq!(a.to_string(), raw);
        assert_eq!(format!("{:?}", *a), format!("{raw:?}"));
        for b in &all {
            assert_eq!(a, b);
        }
    }
}

#[test]
fn rich_shared_shares_rc_spans_zero_copy_and_renders_identically_to_rich() {
    let content: Rc<str> = Rc::from("fn add(a: i32, b: i32) -> i32 { a + b }");
    let spans: Rc<[Span]> = Rc::from([
        Span::new(0, 2).color(Color::WHITE).bold(),
        Span::new(3, 6).color(Color::BLACK),
        Span::new(10, 13).italic(),
        Span::new(32, 37).color(Color::WHITE),
    ]);

    let before = allocs();
    let el_shared = El::rich_shared(Rc::clone(&content), Rc::clone(&spans));
    assert_eq!(allocs() - before, 1, "El::rich_shared must allocate only SharedBox<TextSpec>");
    let spec_a = el_shared.text.as_deref().unwrap();
    assert!(spec_a.wrap);
    assert!(Rc::ptr_eq(spec_a.content.as_shared().unwrap(), &content));
    assert!(Rc::ptr_eq(spec_a.spans.as_shared().unwrap(), &spans));

    // Cloning the element and TextSpec preserves Rc::ptr_eq with zero allocations.
    let before = allocs();
    let el_clone = el_shared.clone();
    let spec_clone = spec_a.clone();
    assert_eq!(allocs() - before, 0, "cloning rich_shared El and TextSpec must allocate 0 bytes");
    assert!(Rc::ptr_eq(el_clone.text.as_deref().unwrap().spans.as_shared().unwrap(), &spans));
    assert!(Rc::ptr_eq(spec_clone.spans.as_shared().unwrap(), &spans));

    // Mutating through `DerefMut` / `as_mut_slice` detaches cleanly (CoW) without modifying `spans`.
    let mut cow_spans = spec_clone.spans.clone();
    cow_spans[0].start = 1;
    assert_eq!(spans[0].start, 0, "CoW mutation must not mutate shared Rc<[Span]>");
    assert_eq!(cow_spans[0].start, 1);

    // `Extend` batches span appends in one allocation.
    let mut batch = SharedSpans::EMPTY;
    batch.extend([Span::new(0, 2).bold(), Span::new(3, 5).italic()]);
    assert_eq!(batch.len(), 2);
    assert_eq!((batch[0].start, batch[1].end), (0, 5));

    // Overlapping, empty/inverted singleton, and trailing empty spans flatten identically to `rich`.
    let overlapping: Rc<[Span]> = Rc::from([Span::new(0, 10).bold(), Span::new(5, 15).italic()]);
    let flat_rich = rich(content.as_ref(), overlapping.to_vec());
    let flat_shared = rich_shared(Rc::clone(&content), overlapping);
    assert_eq!(
        flat_shared.text.as_deref().unwrap().spans.as_slice(),
        flat_rich.text.as_deref().unwrap().spans.as_slice(),
    );
    let empty_singleton = rich_shared(Rc::clone(&content), Rc::from([Span::new(4, 4).bold()]));
    assert!(empty_singleton.text.as_deref().unwrap().spans.is_empty());
    let inverted_singleton = rich_shared(Rc::clone(&content), Rc::from([Span::new(6, 2).bold()]));
    assert!(inverted_singleton.text.as_deref().unwrap().spans.is_empty());
    let trailing_empty = rich_shared(
        Rc::clone(&content),
        Rc::from([Span::new(0, 2).bold(), Span::new(4, 4).italic()]),
    );
    assert_eq!(trailing_empty.text.as_deref().unwrap().spans.len(), 1);
    assert_eq!(trailing_empty.text.as_deref().unwrap().spans[0].end, 2);

    // End-to-end rendering parity between `El::rich_shared` and `rich`.
    struct State {
        use_shared: bool,
        content: Rc<str>,
        spans: Rc<[Span]>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let body = if s.use_shared {
            El::rich_shared(Rc::clone(&s.content), Rc::clone(&s.spans))
        } else {
            rich(s.content.as_ref(), s.spans.to_vec())
        };
        col().size(320.0, 120.0).child(body.key("code").font(style).w_full())
    }

    let mut rt_rich = Runtime::new(
        State { use_shared: false, content: Rc::clone(&content), spans: Rc::clone(&spans) },
        view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt_rich.frame(0.0);

    let mut rt_shared = Runtime::new(
        State { use_shared: true, content: Rc::clone(&content), spans: Rc::clone(&spans) },
        view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt_shared.frame(0.0);

    assert_eq!(rt_shared.instances.len(), rt_rich.instances.len());
    assert_eq!(rt_shared.elements().len(), rt_rich.elements().len());
    let r_rich = rt_rich.elements().into_iter().find(|e| e.key.as_deref() == Some("code")).unwrap();
    let r_shared = rt_shared.elements().into_iter().find(|e| e.key.as_deref() == Some("code")).unwrap();
    assert_eq!(r_shared.rect, r_rich.rect);
    assert_eq!(r_shared.text, r_rich.text);
}

#[test]
fn shared_spans_preserves_span_proof_and_resets_on_mutation() {
    use crate::text::{CertifiedSpans, ColorSpan, SpanProof, reset_span_proof_stats};

    assert_eq!(std::mem::size_of::<ColorSpan>(), 24);
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<SharedSpans>(), 24);
        assert_eq!(std::mem::size_of::<TextSpec>(), 112);
        assert_eq!(std::mem::size_of::<El>(), 160);
    }
    #[cfg(target_pointer_width = "32")]
    {
        assert_eq!(std::mem::size_of::<SharedSpans>(), 12);
    }

    let c1 = crate::color::hex("#c792ea").unwrap();
    let c2 = crate::color::hex("#82aaff").unwrap();
    let cert: CertifiedSpans = [Span::new(0, 2).color(c1), Span::new(3, 7).color(c2)]
        .into_iter()
        .collect();
    assert!(cert.is_paint_only_and_disjoint());

    // `from_certified` and `from_certified_shared` retain `SpanProof` across clones.
    let owned = SharedSpans::from_certified(cert.clone());
    assert!(owned.proof().is_paint_only_and_disjoint());
    assert_eq!(owned.clone().proof(), owned.proof());

    let shared = SharedSpans::from_certified_shared(cert.clone());
    assert!(shared.is_shared());
    assert!(shared.proof().is_paint_only_and_disjoint());
    let shared_clone = shared.clone();
    assert!(Rc::ptr_eq(shared.as_shared().unwrap(), shared_clone.as_shared().unwrap()));
    assert!(shared_clone.proof().is_paint_only_and_disjoint());

    // Any mutating method (`as_mut_slice`, `DerefMut`, `push`, `extend`) clears `SpanProof`.
    let mut mut_owned = owned.clone();
    let _ = mut_owned.as_mut_slice();
    assert_eq!(mut_owned.proof(), SpanProof::UNCERTIFIED);

    let mut mut_unique_shared = SharedSpans::from_certified_shared(cert.clone());
    mut_unique_shared[0].start = 1;
    assert_eq!(mut_unique_shared.proof(), SpanProof::UNCERTIFIED);

    let mut mut_cow = shared_clone;
    mut_cow[0].start = 1;
    assert_eq!(mut_cow.proof(), SpanProof::UNCERTIFIED);
    assert!(shared.proof().is_paint_only_and_disjoint(), "CoW detach must keep original proof");

    let mut pushed = owned.clone();
    pushed.push(Span::new(8, 10).color(c1));
    assert_eq!(pushed.proof(), SpanProof::UNCERTIFIED);

    let mut extended = owned.clone();
    extended.extend([Span::new(8, 10).color(c1)]);
    assert_eq!(extended.proof(), SpanProof::UNCERTIFIED);

    // `clear` restores `SpanProof::EMPTY`.
    extended.clear();
    assert_eq!(extended.proof(), SpanProof::EMPTY);

    // `El::rich_certified` preserves `SpanProof` and skips layout/shape span scans.
    let el_cert = El::rich_certified("fn main() {}", cert);
    let spec = el_cert.text.as_deref().unwrap();
    assert!(spec.spans.proof().is_paint_only_and_disjoint());
    assert!(spec.as_text_input(1.0, false).spans.is_empty());

    reset_span_proof_stats();
    let key_cert = spec.fresh_shape_key_for(spec.content_str(), 1.0);
    let stats = reset_span_proof_stats();
    assert_eq!(stats.scanned, 0, "certified paint-only spans must scan 0 spans during shape_key");
    let plain = text("fn main() {}").wrap();
    let key_plain = plain.text.as_deref().unwrap().fresh_shape_key_for("fn main() {}", 1.0);
    assert_eq!(key_cert, key_plain);
}

#[test]
fn color_span_matches_full_span_rendered_colors_and_invalidates_paint() {
    use crate::text::{ColorSpan, SpanProof, reset_span_proof_stats};

    let kw = crate::color::hex("#c792ea").unwrap();
    let ident = crate::color::hex("#82aaff").unwrap();
    let num = crate::color::hex("#f78c6c").unwrap();
    let updated_kw = crate::color::hex("#4fd6be").unwrap();

    let content: Rc<str> = Rc::from("fn add(x: i32) -> i32 {\n    x + 42\n}");
    let color_spans_v1: Rc<[ColorSpan]> = Rc::from([
        ColorSpan::new(0, 2, kw),
        ColorSpan::new(3, 6, ident),
        ColorSpan::new(32, 34, num),
    ]);
    let color_spans_v2: Rc<[ColorSpan]> = Rc::from([
        ColorSpan::new(0, 2, updated_kw),
        ColorSpan::new(3, 6, ident),
        ColorSpan::new(32, 34, num),
    ]);
    let full_spans_v1: Vec<Span> = color_spans_v1.iter().copied().map(ColorSpan::to_span).collect();
    let full_spans_v2: Vec<Span> = color_spans_v2.iter().copied().map(ColorSpan::to_span).collect();

    // `El::color_spans_shared` keeps `TextCold` unallocated, proves paint-only+disjoint, and
    // reports compact 24 B/span heap bytes.
    let probe = rich(Rc::clone(&content), Vec::new()).color_spans_shared(Rc::clone(&color_spans_v1));
    let probe_spec = probe.text.as_deref().unwrap();
    assert!(probe_spec.cold.get().is_none(), "color_spans_shared must not allocate TextCold");
    assert!(probe_spec.spans.is_color_shared());
    assert_eq!(probe_spec.spans.proof(), SpanProof::EMPTY);
    assert_eq!(probe_spec.spans.as_color_spans().unwrap().len(), 3);
    assert_eq!(probe_spec.spans.heap_bytes(), 3 * 24 / Rc::strong_count(&color_spans_v1));

    reset_span_proof_stats();
    let _ = probe_spec.fresh_shape_key_for(probe_spec.content_str(), 1.0);
    assert_eq!(reset_span_proof_stats().scanned, 0);

    // `SpanProof::verify_color_spans` records classified spans and detects overlap; `from_color_shared`
    // flattens overlapping/unsorted inputs (later span wins) into sorted, disjoint ColorSpans.
    let overlapping: Rc<[ColorSpan]> = Rc::from([
        ColorSpan::new(0, 6, kw),
        ColorSpan::new(3, 8, ident),
    ]);
    reset_span_proof_stats();
    let raw_proof = SpanProof::verify_color_spans(&overlapping);
    assert!(raw_proof.is_paint_only() && !raw_proof.is_sorted_disjoint());
    assert_eq!(reset_span_proof_stats().classified, 2);

    let ov = SharedSpans::from_color_shared(overlapping);
    assert!(ov.proof().is_paint_only_and_disjoint());
    assert_eq!(ov.len(), 2);
    assert!(!ov.is_empty());
    assert_eq!(ov.as_color_spans().unwrap(), &[ColorSpan::new(0, 3, kw), ColorSpan::new(3, 8, ident)]);
    assert_eq!(ov.color_at(1), Some(kw));
    assert_eq!(ov.color_at(4), Some(ident));
    assert_eq!(ov.color_at(9), None);
    assert_eq!(ov.iter_spans().count(), 2);

    // `owned_heap_bytes` counts 24 B/span when uniquely owned and 0 when shared.
    let unique_cs = SharedSpans::from_color_shared(Rc::from([ColorSpan::new(0, 2, kw)]));
    assert_eq!(unique_cs.owned_heap_bytes(), 24);
    let _shared_copy = unique_cs.clone();
    assert_eq!(unique_cs.owned_heap_bytes(), 0);

    struct State {
        use_color_spans: bool,
        content: Rc<str>,
        color_spans: Rc<[ColorSpan]>,
        full_spans: Vec<Span>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0).mono().lh(20.0);
        let body = if s.use_color_spans {
            rich(Rc::clone(&s.content), Vec::new()).color_spans_shared(Rc::clone(&s.color_spans))
        } else {
            rich(Rc::clone(&s.content), s.full_spans.clone())
        };
        col().size(320.0, 120.0).child(body.key("code").font(style).by_line().w_full())
    }

    let glyph_sig = |rt: &Runtime<State>| -> Vec<([u32; 4], [u32; 4], [u32; 4])> {
        rt.instances
            .iter()
            .map(|inst| {
                (
                    inst.rect.map(f32::to_bits),
                    inst.fill.map(f32::to_bits),
                    inst.params.map(f32::to_bits),
                )
            })
            .collect()
    };

    let mut rt_full = Runtime::new(
        State {
            use_color_spans: false,
            content: Rc::clone(&content),
            color_spans: Rc::clone(&color_spans_v1),
            full_spans: full_spans_v1,
        },
        view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt_full.frame(0.0);

    let mut rt_color = Runtime::new(
        State {
            use_color_spans: true,
            content: Rc::clone(&content),
            color_spans: Rc::clone(&color_spans_v1),
            full_spans: Vec::new(),
        },
        view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt_color.frame(0.0);

    let sig_v1_full = glyph_sig(&rt_full);
    let sig_v1_color = glyph_sig(&rt_color);
    assert!(!sig_v1_color.is_empty());
    assert_eq!(sig_v1_color, sig_v1_full, "ColorSpan must paint identical glyph quads and colours to Span");

    // Updating `color_spans` on an existing retained runtime must invalidate paint cleanly.
    rt_color.update(|s, _| {
        s.color_spans = Rc::clone(&color_spans_v2);
    });
    rt_color.frame(1.0 / 60.0);

    rt_full.update(|s, _| {
        s.full_spans = full_spans_v2;
    });
    rt_full.frame(1.0 / 60.0);

    let sig_v2_color = glyph_sig(&rt_color);
    let sig_v2_full = glyph_sig(&rt_full);
    assert_ne!(sig_v2_color, sig_v1_color, "updated ColorSpan colour must invalidate retained paint");
    assert_eq!(sig_v2_color, sig_v2_full, "updated ColorSpan must match updated Span bit-for-bit");

    // Snapshot export sees `ColorSpan` syntax colours directly via `color_at`.
    let snap = rt_color.frame_snapshot(0.0);
    let has_updated_kw = snap.snapshot.commands.iter().any(|cmd| {
        matches!(cmd, crate::PaintCommand::Text(run) if run.color == updated_kw)
    });
    assert!(has_updated_kw, "frame_snapshot must carry ColorSpan syntax colours");
}

#[test]
fn color_spans_survive_pills_dir_by_paragraph_and_keep_custom_measurer_parity() {
    use std::cell::Cell;

    use crate::text::{CertifiedSpans, ColorSpan, FontConfig, MeasuredText, TextMeasureRequest, TextMeasurer, TextSystem};

    let kw = crate::color::hex("#c792ea").unwrap();
    let ident = crate::color::hex("#82aaff").unwrap();
    let mixed = "fn x\nשלום";
    let rtl_start = 5u32;
    let rtl_end = mixed.len() as u32;
    let cs: Rc<[ColorSpan]> = Rc::from([
        ColorSpan::new(0, 2, kw),
        ColorSpan::new(rtl_start, rtl_end, ident),
    ]);

    // `.pill()` after `.color_spans_shared()` preserves existing colour spans.
    let with_pill = text(mixed)
        .color_spans_shared(Rc::clone(&cs))
        .pill(3..4, crate::PillStyle::default());
    let pill_spec = with_pill.text.as_deref().unwrap();
    assert_eq!(pill_spec.spans.color_at(0), Some(kw));
    assert_eq!(pill_spec.spans.color_at(rtl_start as usize), Some(ident));

    // `dir_by_paragraph` splits mixed LTR/RTL paragraphs and preserves clipped `ColorSpan`s.
    let split = text(mixed).color_spans_shared(Rc::clone(&cs)).dir_by_paragraph();
    assert_eq!(split.children.len(), 2);
    let p0 = split.children[0].text.as_deref().unwrap();
    let p1 = split.children[1].text.as_deref().unwrap();
    assert!(p0.spans.is_color_shared());
    assert!(p1.spans.is_color_shared());
    assert_eq!(p0.spans.color_at(0), Some(kw));
    assert_eq!(p1.spans.color_at(0), Some(ident));

    // Custom `TextMeasurer` behaves identically for `rich`, `rich_certified`, and `color_spans_shared`:
    // all bypass `try_layout_custom`, while plain `text` invokes the measurer.
    struct CountingMeasurer(Rc<Cell<usize>>);
    impl TextMeasurer for CountingMeasurer {
        fn layout(&self, _req: &TextMeasureRequest<'_>) -> Option<MeasuredText> {
            self.0.set(self.0.get() + 1);
            None
        }
    }

    fn measurer_view(s: &(u8, Color), _: &mut Cx<(u8, Color)>) -> El {
        let (kind, kw_c) = *s;
        let el = match kind {
            0 => text("fn main()"),
            1 => rich("fn main()", vec![Span::new(0, 2).color(kw_c)]),
            2 => {
                let cert: CertifiedSpans = [Span::new(0, 2).color(kw_c)].into_iter().collect();
                El::rich_certified("fn main()", cert)
            }
            _ => rich("fn main()", Vec::new()).color_spans_shared(Rc::from([ColorSpan::new(0, 2, kw_c)])),
        };
        col().size(200.0, 60.0).child(el.key("t").w_full())
    }

    let run_kind = |kind: u8| -> usize {
        let calls = Rc::new(Cell::new(0));
        let ts = TextSystem::with_config(FontConfig::new().measurer(Rc::new(CountingMeasurer(Rc::clone(&calls)))));
        let mut rt = Runtime::with_text((kind, kw), measurer_view, (200.0, 60.0), Env::new(true, 1.0), ts);
        rt.frame(0.0);
        calls.get()
    };

    assert!(run_kind(0) > 0, "plain text must invoke custom TextMeasurer");
    assert_eq!(run_kind(1), 0, "rich text must bypass custom TextMeasurer");
    assert_eq!(run_kind(2), 0, "rich_certified must match rich on custom TextMeasurer");
    assert_eq!(run_kind(3), 0, "color_spans_shared must match rich on custom TextMeasurer");
}

#[test]
fn text_input_zero_copy_shared_spans_fast_path_and_slow_path_parity() {
    use crate::text::{CertifiedSpans, ColorSpan};
    use crate::{Ime, PaintCommand, TextEdit, text_input};

    let kw = crate::color::hex("#c792ea").unwrap();
    let ident = crate::color::hex("#82aaff").unwrap();
    let src = "fn main() { let x = 1; }";
    let color_rc: Rc<[ColorSpan]> = Rc::from([ColorSpan::new(0, 2, kw), ColorSpan::new(3, 7, ident)]);
    let span_rc: Rc<[Span]> = Rc::from([Span::new(0, 2).color(kw), Span::new(3, 7).color(ident)]);
    let edit = TextEdit::new(src);
    let style = TextStyle::new(14.0, 400.0);

    // 1. Plain direct-display text_input shares `ColorShared` zero-copy across InputSpec and TextSpec.
    let el_color = text_input(&edit, style).color_spans_shared(Rc::clone(&color_rc));
    let inp_color = el_color.cold.get().and_then(|c| c.input.as_deref()).expect("input spec");
    let txt_color = el_color.text.as_deref().expect("text spec");
    assert!(inp_color.decorations.is_color_shared());
    assert!(txt_color.spans.is_color_shared());
    assert!(
        Rc::ptr_eq(inp_color.decorations.as_color_shared().unwrap(), &color_rc)
            && Rc::ptr_eq(txt_color.spans.as_color_shared().unwrap(), &color_rc),
        "color_spans_shared on plain direct-display text_input must share Rc<[ColorSpan]> zero-copy"
    );

    // 2. `spans_shared` and `spans_certified` also share / preserve proof on plain direct-display fields.
    let el_shared = text_input(&edit, style).spans_shared(Rc::clone(&span_rc));
    let txt_shared = el_shared.text.as_deref().expect("text spec");
    assert!(
        Rc::ptr_eq(txt_shared.spans.as_shared().unwrap(), &span_rc),
        "spans_shared on plain direct-display text_input must share Rc<[Span]> zero-copy"
    );

    let cert: CertifiedSpans = [Span::new(0, 2).color(kw), Span::new(3, 7).color(ident)].into_iter().collect();
    let el_cert = text_input(&edit, style).spans_certified(cert);
    let txt_cert = el_cert.text.as_deref().expect("text spec");
    assert!(txt_cert.spans.proof().is_paint_only_and_disjoint());

    // 3. `InputSpec::decorations` PartialEq matches across ColorShared and full Span forms in O(1) for ptr_eq.
    let el_color2 = text_input(&edit, style).color_spans_shared(Rc::clone(&color_rc));
    let inp_color2 = el_color2.cold.get().and_then(|c| c.input.as_deref()).unwrap();
    let inp_shared = el_shared.cold.get().and_then(|c| c.input.as_deref()).unwrap();
    assert_eq!(inp_color.decorations, inp_color2.decorations);
    assert_eq!(inp_color.decorations, inp_shared.decorations);

    // 4. Slow path: `.conceal(...)` after `.color_spans_shared(...)` maps ColorSpan through DisplayMap.
    let el_concealed = text_input(&edit, style).color_spans_shared(Rc::clone(&color_rc)).conceal([0..3]);
    let txt_concealed = el_concealed.text.as_deref().expect("text spec");
    assert_eq!(
        txt_concealed.spans.color_at(0),
        Some(ident),
        "concealed fallback must remap ColorSpan offsets onto displayed bytes"
    );

    // 5. Transparent placeholder underline still resolves on plain direct-display fields.
    let el_ul = text_input(&edit, style).color(kw).spans(vec![Span::new(0, 2).underline(Color::TRANSPARENT)]);
    let ul_span = &el_ul.text.as_deref().unwrap().spans.as_slice()[0];
    assert_eq!(ul_span.underline, Some(kw));

    // 6. Runtime frame_snapshot parity: plain and IME preedit both paint `kw` on `text_input`.
    struct S {
        edit: TextEdit,
        spans: Rc<[ColorSpan]>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().size(240.0, 80.0).child(
            text_input(&s.edit, TextStyle::new(14.0, 400.0))
                .key("inp")
                .w_full()
                .on_edit(|s: &mut S| &mut s.edit)
                .color_spans_shared(Rc::clone(&s.spans)),
        )
    }
    let mut rt = Runtime::new(S { edit: TextEdit::new(src), spans: Rc::clone(&color_rc) }, view, (240.0, 80.0), Env::new(true, 1.0));
    let snap = rt.frame_snapshot(0.0).snapshot;
    assert!(
        snap.commands.iter().any(|c| matches!(c, PaintCommand::Text(run) if run.color == kw)),
        "text_input with ColorShared must paint syntax color"
    );
    let rect = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("inp")).unwrap().rect;
    rt.pointer_down(rect[0] + 4.0, rect[1] + 4.0);
    rt.pointer_up(rect[0] + 4.0, rect[1] + 4.0);
    rt.frame(1.0 / 60.0);
    rt.ime(Ime::Preedit("X".into(), Some((1, 1)), Vec::new()));
    let snap_ime = rt.frame_snapshot(1.0 / 60.0).snapshot;
    assert!(
        snap_ime.commands.iter().any(|c| matches!(c, PaintCommand::Text(run) if run.color == kw)),
        "text_input with ColorShared must keep syntax color during IME preedit"
    );
}

#[test]
fn text_str_from_args_and_text_fmt_cover_empty_inline_pooled_and_owned_tiers() {
    use crate::el::pool::{clear_pool, pool_stats, reset_pool_stats};
    use crate::el::text_fmt;

    clear_pool();
    reset_pool_stats();

    // 1. Static literal `format_args!` stays zero-alloc `TextStr::Static` regardless of length.
    let before = allocs();
    let lit = TextStr::from_args(format_args!(
        "static literal well beyond inline capacity of 22 bytes"
    ));
    let empty_lit = TextStr::from_args(format_args!(""));
    let empty_dyn = TextStr::from_args(format_args!("{}", std::hint::black_box("")));
    assert_eq!(
        allocs() - before,
        0,
        "literal and empty TextStr::from_args must allocate 0 bytes",
    );
    assert!(lit.is_static() && lit.heap_bytes() == 0);
    assert!(empty_lit.is_static() && empty_lit.is_empty());
    assert!(empty_dyn.is_static() && empty_dyn.is_empty());

    // 2. Dynamic `<= INLINE_CAP` (22 B on 64-bit, 10 B on 32-bit) writes directly into
    //    `InlineTextStr` on the stack with 0 heap allocations.
    let slot = "slot-4";
    let tick = 12u64;
    let max_inline_str = "a".repeat(INLINE_CAP - 1);
    let dyn_seven = std::hint::black_box(7u8);
    let before = allocs();
    let short_dyn = TextStr::from_args(format_args!("{slot} #{tick}"));
    let exact_cap = TextStr::from_args(format_args!("{max_inline_str}Z"));
    let utf8_inline = TextStr::from_args(format_args!("é{dyn_seven}"));
    assert_eq!(
        allocs() - before,
        0,
        "<= INLINE_CAP TextStr::from_args must allocate 0 bytes on heap",
    );
    assert!(short_dyn.is_inline() && short_dyn == "slot-4 #12" && short_dyn.heap_bytes() == 0);
    assert!(exact_cap.is_inline() && exact_cap.len() == INLINE_CAP && exact_cap.heap_bytes() == 0);
    assert!(utf8_inline.is_inline() && utf8_inline == "é7");

    // 2b. A `Display` impl returning `Err(fmt::Error)` returns `TextStr::EMPTY` without panicking.
    struct FailingDisplay;
    impl fmt::Display for FailingDisplay {
        fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result {
            Err(fmt::Error)
        }
    }
    let failed = TextStr::from_args(format_args!("prefix {}", FailingDisplay));
    assert_eq!(failed, "");
    assert!(failed.is_static() && failed.is_empty() && failed.heap_bytes() == 0);

    // 3. Dynamic `23..=96 B` (11..=96 B on 32-bit) formats on stack and reuses `EL_POOL.exact_str_bufs`.
    let mid_prefix = "x".repeat(30);
    let mid_el = text_fmt(format_args!("{mid_prefix}#1"));
    assert_eq!(mid_el.text.as_deref().unwrap().content.as_str().len(), 32);
    drop(mid_el); // parks the exact 32-byte buffer + TextSpec in EL_POOL

    reset_pool_stats();
    let before = allocs();
    let mid_reused = text_fmt(format_args!("{mid_prefix}#2"));
    assert_eq!(
        allocs() - before,
        0,
        "warm pooled 23..=96 B text_fmt must reuse exact_str_bufs + TextSpec with 0 heap allocs",
    );
    assert_eq!(mid_reused.text.as_deref().unwrap().content.as_str(), format!("{mid_prefix}#2"));
    let stats = pool_stats();
    assert_eq!(stats.exact_str_hits, 1);
    assert_eq!(stats.exact_str_misses, 0);
    drop(mid_reused);

    // Exact 96-byte boundary uses the exact-str pool rather than overflowing to `String`.
    let edge96_prefix = "y".repeat(94);
    let edge96 = text_fmt(format_args!("{edge96_prefix}#9"));
    assert_eq!(edge96.text.as_deref().unwrap().content.as_str().len(), 96);
    drop(edge96);
    reset_pool_stats();
    let before = allocs();
    let edge96_reused = text_fmt(format_args!("{edge96_prefix}#8"));
    assert_eq!(allocs() - before, 0);
    assert_eq!(pool_stats().exact_str_hits, 1);
    drop(edge96_reused);

    // 4. Dynamic `> 96 B` falls back cleanly to owned exact-fit `Box<str>` (including UTF-8).
    let long_prefix = "α".repeat(55); // 110 bytes > 96
    let long_str = TextStr::from_args(format_args!("{long_prefix} #{tick}"));
    let expected_long = format!("{long_prefix} #{tick}");
    assert_eq!(long_str.as_str(), expected_long);
    assert_eq!(long_str.capacity(), expected_long.len());
    assert!(!long_str.is_inline() && !long_str.is_static());

    // 5. `IntoTextStr` / `From<fmt::Arguments>` parity with `el::text_fmt`.
    let via_fmt = text_fmt(format_args!("{slot} #{tick}"));
    let via_text = text(format_args!("{slot} #{tick}"));
    assert_eq!(
        via_fmt.text.as_deref().unwrap().content,
        via_text.text.as_deref().unwrap().content,
    );
}

#[test]
fn text_str_bytes_ord_hash_and_content_eq_across_variants() {
    use std::borrow::{Borrow, Cow};
    use std::cmp::Ordering;
    use std::collections::HashMap;

    use crate::PositionedText;

    assert_eq!(TextStr::EMPTY.as_bytes(), b"");
    assert_eq!(TextStr::EMPTY.len(), 0);
    assert!(TextStr::EMPTY.is_empty());

    // Multi-byte UTF-8 <= 10 B stays inline on both 32-bit and 64-bit targets.
    let raw = "café🦀";
    assert_eq!(raw.len(), 9);
    let v_static = TextStr::from_static(raw);
    let v_inline = TextStr::from(raw);
    let v_shared = TextStr::from(Rc::<str>::from(raw));
    let v_owned = TextStr::owned_from_str(raw);
    assert!(v_static.is_static() && v_inline.is_inline() && v_shared.is_shared());
    assert!(!v_owned.is_static() && !v_owned.is_inline() && !v_owned.is_shared());

    let TextStr::Inline(inline) = &v_inline else {
        panic!("expected Inline variant for {raw:?}");
    };
    assert_eq!(inline.as_bytes(), raw.as_bytes());
    assert_eq!(inline.len(), raw.len());
    assert!(!inline.is_empty());
    assert_eq!(inline.as_str(), raw);

    let owned_string = String::from(raw);
    let other_string = String::from("other");
    let cow_b: Cow<'_, str> = Cow::Borrowed(raw);
    let cow_o: Cow<'_, str> = Cow::Owned(owned_string.clone());
    let rc_eq: Rc<str> = Rc::from(raw);
    let rc_ne: Rc<str> = Rc::from("other");
    let all = [&v_static, &v_inline, &v_shared, &v_owned];

    #[derive(Default)]
    struct LogHasher(Vec<u8>);
    impl Hasher for LogHasher {
        fn finish(&self) -> u64 { 0 }
        fn write(&mut self, bytes: &[u8]) { self.0.extend_from_slice(bytes); }
    }
    fn recorded_hash<T: Hash + ?Sized>(v: &T) -> Vec<u8> {
        let mut h = LogHasher::default();
        v.hash(&mut h);
        h.0
    }
    let expected_str_bytes = recorded_hash(raw);
    let slice_hash_bytes = recorded_hash(raw.as_bytes());
    assert_ne!(expected_str_bytes, slice_hash_bytes);

    for s in all {
        assert_eq!(s.as_bytes(), raw.as_bytes());
        assert_eq!(s.len(), raw.len());
        assert!(!s.is_empty());
        assert_eq!(AsRef::<[u8]>::as_ref(s), raw.as_bytes());

        assert!(<TextStr as PartialEq<str>>::eq(s, raw));
        assert!(<str as PartialEq<TextStr>>::eq(raw, s));
        assert!(!<TextStr as PartialEq<str>>::eq(s, "other"));
        assert!(*s == raw && raw == *s && *s != "other" && "other" != *s);
        assert!(*s == owned_string && owned_string == *s && *s != other_string);
        assert!(*s == cow_b && cow_b == *s && *s == cow_o && cow_o == *s);
        assert!(*s == rc_eq && rc_eq == *s && *s != rc_ne);

        let borrowed: &str = s.borrow();
        assert_eq!(borrowed, raw);
        assert_eq!(hash_val(s), hash_val(&raw));
        assert_eq!(recorded_hash(s), expected_str_bytes, "TextStr::hash must preserve str::hash for Borrow<str>");

        let mut map = HashMap::new();
        map.insert(s.clone(), 42usize);
        assert_eq!(map.get(raw), Some(&42));
        for t in all {
            assert_eq!(s, t);
        }
    }

    let ordered: [TextStr; 9] = [
        TextStr::EMPTY,
        TextStr::from("R0C0"),
        TextStr::from_static("R0C1"),
        TextStr::from(Rc::<str>::from("a")),
        TextStr::from("café"),
        TextStr::owned_from_str("z"),
        TextStr::from("é"),
        TextStr::from("中"),
        TextStr::from("🦀"),
    ];
    for a in &ordered {
        for b in &ordered {
            let expected: Ordering = a.as_str().cmp(b.as_str());
            assert_eq!(a.cmp(b), expected);
            assert_eq!(a.partial_cmp(b), Some(expected));
        }
    }

    let sp_inline = TextSpec::new(TextStr::from("AB"));
    let sp_static = TextSpec::new(TextStr::from_static("AB"));
    let sp_diff = TextSpec::new(TextStr::from("AC"));
    let mut sp_cold = TextSpec::new(TextStr::owned_from_str("AB"));
    sp_cold.cold.text_indent = 4.0;
    let sp_pos = TextSpec::new_positioned(PositionedText::new("AB", vec![[0.0, 0.0, 8.0, 12.0]; 2]));
    for sp in [&sp_inline, &sp_static, &sp_cold, &sp_pos] {
        assert_eq!(sp.content_bytes(), b"AB");
        assert!(sp.content_eq(&sp_inline) && sp_inline.content_eq(sp));
        assert!(!sp.content_eq(&sp_diff));
    }
    assert!(sp_cold.content_eq(&sp_pos) && sp_pos.content_eq(&sp_static));
}
