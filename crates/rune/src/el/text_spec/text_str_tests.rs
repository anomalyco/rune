use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use super::*;
use crate::el::text_spec::{SharedSpans, TextSpec};
use crate::tooling::test_alloc::allocs;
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
    // Direct TextStr conversions: zero heap allocations for short literals, Static, and Rc<str>.
    let shared: Rc<str> = Rc::from("shared content that is well beyond inline capacity");
    let before = allocs();
    let s_empty = TextStr::from("");
    let s_short = TextStr::from("Static Label");
    let s_static = TextStr::from_static("a long static label that exceeds inline capacity easily");
    let s_shared = TextStr::from(Rc::clone(&shared));
    let s_shared_clone = s_shared.clone();
    let s_static_clone = s_static.clone();
    let s_short_clone = s_short.clone();
    assert_eq!(allocs() - before, 0, "TextStr Static/Inline/Shared construction and clone must allocate 0 bytes");

    assert!(s_empty.is_static() && s_empty.is_empty() && s_empty.capacity() == 0 && s_empty.heap_bytes() == 0);
    assert!(s_short.is_inline() && s_short == "Static Label" && s_short.capacity() == 0 && s_short.heap_bytes() == 0);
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
fn text_str_eq_hash_and_heap_accounting_are_consistent_across_variants() {
    let raw = "hello world";
    let v_static = TextStr::from_static(raw);
    let v_inline = TextStr::from(raw);
    let v_shared = TextStr::from(Rc::<str>::from(raw));
    let v_owned = TextStr::from(raw.to_owned());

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

    // Mutating through `as_mut_slice` detaches cleanly (CoW) without modifying the original Rc.
    let mut cow_spans = spec_clone.spans.clone();
    cow_spans.as_mut_slice()[0].start = 1;
    assert_eq!(spans[0].start, 0, "CoW mutation must not mutate shared Rc<[Span]>");
    assert_eq!(cow_spans[0].start, 1);

    // Overlapping spans passed to `rich_shared` flatten identically to `rich`.
    let overlapping: Rc<[Span]> = Rc::from([Span::new(0, 10).bold(), Span::new(5, 15).italic()]);
    let flat_rich = rich(content.as_ref(), overlapping.to_vec());
    let flat_shared = rich_shared(Rc::clone(&content), overlapping);
    assert_eq!(
        flat_shared.text.as_deref().unwrap().spans.as_slice(),
        flat_rich.text.as_deref().unwrap().spans.as_slice(),
    );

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