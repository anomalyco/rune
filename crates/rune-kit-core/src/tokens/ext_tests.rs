use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use rune::{Color, Cx, Env, HourCycle, Runtime, col, memo, text};

use super::*;
use crate::{KitCx, KitEnv, KitTheme};

const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const GREEN: Color = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };
const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };

#[derive(Clone, Debug, PartialEq)]
struct ChatTokens {
    bubble_bg: Color,
    bubble_fg: Color,
    meta_fg: Color,
    bubble_radius: f32,
    font_size: f32,
}

impl KitExt for ChatTokens {
    fn derive(kit: &Kit) -> Self {
        Self {
            bubble_bg: kit.c.layer_02,
            bubble_fg: kit.c.text_base,
            meta_fg: kit.c.text_muted,
            bubble_radius: kit.radius.lg,
            font_size: kit.ty.ui.size,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct TimelineTokens {
    accent: Color,
    lane_height: f32,
    dark: bool,
}

impl KitExt for TimelineTokens {
    fn derive(kit: &Kit) -> Self {
        Self {
            accent: kit.c.bg_accent,
            lane_height: kit.ty.ui.line_height + 8.0,
            dark: kit.dark,
        }
    }
}

#[derive(Clone, PartialEq)]
struct NonDebugTokens(u32);

impl KitExt for NonDebugTokens {
    fn derive(kit: &Kit) -> Self {
        Self(if kit.dark { 1 } else { 0 })
    }
}

#[derive(Clone)]
struct TrackedTokens(Arc<()>);

impl KitExt for TrackedTokens {
    fn derive(_: &Kit) -> Self {
        Self(Arc::new(()))
    }
}

fn assert_send_sync<T: Send + Sync + 'static>() {}

#[test]
fn kit_and_extensions_are_send_sync_and_pointer_sized() {
    assert_send_sync::<Kit>();
    assert_send_sync::<KitExtensions>();
    assert_eq!(std::mem::size_of::<KitExtensions>(), std::mem::size_of::<usize>());
}

#[test]
fn empty_extensions_default_and_clone_without_allocating() {
    let empty = KitExtensions::new();
    assert!(empty.is_empty());
    assert_eq!(empty.len(), 0);
    assert!(empty.0.is_none());
    assert!(!empty.contains::<ChatTokens>());
    assert!(empty.get::<ChatTokens>().is_none());

    let default_empty = KitExtensions::default();
    assert!(default_empty.0.is_none());

    let cloned = empty.clone();
    assert!(cloned.0.is_none());
    assert!(cloned.is_empty());

    let kit = Kit::neutral(true);
    assert!(kit.extensions.0.is_none());
    assert!(kit.clone().extensions.0.is_none());
    assert_eq!(format!("{:?}", kit.extensions), "KitExtensions { len: 0 }");
}

#[test]
fn ext_returns_owned_on_derive_and_borrowed_on_override() {
    let kit = Kit::neutral(true);
    assert!(kit.ext_override::<ChatTokens>().is_none());

    let derived = kit.ext::<ChatTokens>();
    assert!(matches!(derived, Cow::Owned(_)));
    assert_eq!(derived.bubble_bg, kit.c.layer_02);
    assert_eq!(derived.bubble_fg, kit.c.text_base);
    assert_eq!(derived.meta_fg, kit.c.text_muted);
    assert_eq!(derived.bubble_radius, kit.radius.lg);
    assert_eq!(derived.font_size, kit.ty.ui.size);

    let custom = ChatTokens {
        bubble_bg: RED,
        bubble_fg: GREEN,
        meta_fg: BLUE,
        bubble_radius: 14.0,
        font_size: 16.0,
    };
    let themed = kit.with_ext(custom.clone());
    assert_eq!(themed.ext_override::<ChatTokens>(), Some(&custom));

    let overridden = themed.ext::<ChatTokens>();
    assert!(matches!(overridden, Cow::Borrowed(_)));
    assert_eq!(&*overridden, &custom);
    assert!(std::ptr::eq(&*overridden, themed.ext_override::<ChatTokens>().unwrap()));
}

#[test]
fn derived_tokens_reflect_post_hoc_edits_while_explicit_overrides_persist() {
    let base = Kit::neutral(true);
    let base_chat = base.ext::<ChatTokens>().into_owned();
    let base_timeline = base.ext::<TimelineTokens>().into_owned();
    assert_eq!(base_timeline.accent, base.c.bg_accent);

    // Post-hoc mutation of Kit::c is reflected immediately without stale caching.
    let mut edited = base.clone();
    edited.c.layer_02 = BLUE;
    edited.c.text_base = GREEN;
    let edited_chat = edited.ext::<ChatTokens>();
    assert!(matches!(edited_chat, Cow::Owned(_)));
    assert_eq!(edited_chat.bubble_bg, BLUE);
    assert_eq!(edited_chat.bubble_fg, GREEN);

    // increased_contrast() lifts derived tokens immediately.
    let hc = base.increased_contrast();
    let hc_chat = hc.ext::<ChatTokens>();
    assert!(matches!(hc_chat, Cow::Owned(_)));
    assert_eq!(hc_chat.meta_fg, hc.c.text_muted);
    assert_ne!(hc_chat.meta_fg, base_chat.meta_fg);

    // with_text_scale() scales derived typography immediately.
    let scaled = base.with_text_scale(1.5);
    let scaled_chat = scaled.ext::<ChatTokens>();
    assert!(matches!(scaled_chat, Cow::Owned(_)));
    assert_eq!(scaled_chat.font_size, scaled.ty.ui.size);
    assert_ne!(scaled_chat.font_size, base_chat.font_size);

    // Explicit overrides survive post-hoc edits, increased_contrast, and with_text_scale,
    // while non-overridden extension types still derive freshly from the transformed kit.
    let custom = ChatTokens {
        bubble_bg: RED,
        bubble_fg: GREEN,
        meta_fg: BLUE,
        bubble_radius: 12.0,
        font_size: 15.0,
    };
    let mut overridden = base.with_ext(custom.clone());
    overridden.c.layer_02 = BLUE;
    assert_eq!(overridden.ext::<ChatTokens>(), Cow::Borrowed(&custom));

    let overridden_hc = overridden.increased_contrast();
    assert_eq!(overridden_hc.ext::<ChatTokens>(), Cow::Borrowed(&custom));

    let overridden_scaled = overridden.with_text_scale(1.5);
    assert_eq!(overridden_scaled.ext::<ChatTokens>(), Cow::Borrowed(&custom));
    let scaled_timeline = overridden_scaled.ext::<TimelineTokens>();
    assert!(matches!(scaled_timeline, Cow::Owned(_)));
    assert_ne!(scaled_timeline.lane_height, base_timeline.lane_height);
    assert_eq!(scaled_timeline.lane_height, overridden_scaled.ty.ui.line_height + 8.0);
}

#[test]
fn cow_isolation_multiple_types_replacement_and_non_debug_formatting() {
    let custom_chat = ChatTokens {
        bubble_bg: RED,
        bubble_fg: GREEN,
        meta_fg: BLUE,
        bubble_radius: 10.0,
        font_size: 14.0,
    };
    let custom_timeline = TimelineTokens { accent: BLUE, lane_height: 36.0, dark: true };

    let mut kit_a = Kit::neutral(true);
    kit_a
        .set_ext(custom_chat.clone())
        .set_ext(custom_timeline.clone())
        .set_ext(NonDebugTokens(42));
    assert_eq!(kit_a.extensions.len(), 3);
    assert!(kit_a.extensions.contains::<ChatTokens>());
    assert!(kit_a.extensions.contains::<TimelineTokens>());
    assert!(kit_a.extensions.contains::<NonDebugTokens>());
    assert_eq!(format!("{:?}", kit_a.extensions), "KitExtensions { len: 3 }");
    assert!(format!("{kit_a:?}").contains("KitExtensions { len: 3 }"));

    // Cloning shares the backing Arc until mutated.
    let mut kit_b = kit_a.clone();
    assert!(Arc::ptr_eq(
        kit_a.extensions.0.as_ref().unwrap(),
        kit_b.extensions.0.as_ref().unwrap(),
    ));

    // Removing an absent type on a shared clone does not trigger a CoW clone.
    assert!(!kit_b.remove_ext::<TrackedTokens>());
    assert!(Arc::ptr_eq(
        kit_a.extensions.0.as_ref().unwrap(),
        kit_b.extensions.0.as_ref().unwrap(),
    ));

    // Replacing one entry on kit_b detaches only kit_b; kit_a keeps its original values.
    let updated_chat = ChatTokens { bubble_bg: GREEN, ..custom_chat.clone() };
    kit_b.set_ext(updated_chat.clone());
    assert!(!Arc::ptr_eq(
        kit_a.extensions.0.as_ref().unwrap(),
        kit_b.extensions.0.as_ref().unwrap(),
    ));
    assert_eq!(kit_a.ext::<ChatTokens>(), Cow::Borrowed(&custom_chat));
    assert_eq!(kit_b.ext::<ChatTokens>(), Cow::Borrowed(&updated_chat));
    assert_eq!(kit_b.ext::<TimelineTokens>(), Cow::Borrowed(&custom_timeline));
    assert_eq!(kit_b.ext::<NonDebugTokens>().0, 42);

    // Clearing kit_b resets it to the zero-allocation empty state without affecting kit_a.
    kit_b.extensions.clear();
    assert!(kit_b.extensions.0.is_none());
    assert!(kit_b.extensions.is_empty());
    assert_eq!(kit_a.extensions.len(), 3);
    assert_eq!(kit_a.ext::<ChatTokens>(), Cow::Borrowed(&custom_chat));
}

#[test]
fn remove_ext_drops_arc_immediately_and_resets_empty_storage() {
    let probe_a = Arc::new(());
    let probe_b = Arc::new(());

    let mut kit = Kit::neutral(true)
        .with_ext(TrackedTokens(Arc::clone(&probe_a)))
        .with_ext(NonDebugTokens(7));
    assert_eq!(Arc::strong_count(&probe_a), 2);
    assert_eq!(Arc::strong_count(&kit.ext_override::<TrackedTokens>().unwrap().0), 2);
    assert_eq!(kit.extensions.len(), 2);

    // Removing one of two entries drops its Arc immediately while keeping the other entry.
    assert!(kit.remove_ext::<TrackedTokens>());
    assert_eq!(Arc::strong_count(&probe_a), 1);
    assert_eq!(kit.extensions.len(), 1);
    assert!(kit.ext_override::<TrackedTokens>().is_none());
    assert_eq!(kit.ext::<NonDebugTokens>().0, 7);

    // Removing the last entry drops storage back to None.
    assert!(kit.remove_ext::<NonDebugTokens>());
    assert!(kit.extensions.is_empty());
    assert!(kit.extensions.0.is_none());
    assert!(!kit.remove_ext::<NonDebugTokens>());

    // Single-entry removal also drops the Arc immediately without an extra allocation.
    let mut single = Kit::neutral(true).with_ext(TrackedTokens(Arc::clone(&probe_b)));
    assert_eq!(Arc::strong_count(&probe_b), 2);
    assert!(single.remove_ext::<TrackedTokens>());
    assert_eq!(Arc::strong_count(&probe_b), 1);
    assert!(single.extensions.0.is_none());
}

#[test]
fn kit_theme_with_ext_invalidates_scoped_memos_and_preserves_env_reactivity() {
    let base = KitTheme::neutral();
    let red_chat = ChatTokens {
        bubble_bg: RED,
        bubble_fg: GREEN,
        meta_fg: BLUE,
        bubble_radius: 12.0,
        font_size: 13.0,
    };
    let blue_chat = ChatTokens { bubble_bg: BLUE, ..red_chat.clone() };

    let themed_red = base.with_ext(red_chat.clone());
    let themed_red_fresh = base.with_ext(red_chat.clone());
    let themed_blue = base.with_ext(blue_chat);
    assert_ne!(themed_red.id(), base.id());
    assert_ne!(themed_red_fresh.id(), themed_red.id());
    assert_ne!(themed_blue.id(), themed_red.id());

    // Follows KitEnv (dark/light) for base kit while keeping the extension override.
    let dark_kit = themed_red.kit(&KitEnv::new(true));
    let light_kit = themed_red.kit(&KitEnv::new(false));
    assert!(dark_kit.dark);
    assert!(!light_kit.dark);
    assert_eq!(dark_kit.ext::<ChatTokens>(), Cow::Borrowed(&red_chat));
    assert_eq!(light_kit.ext::<ChatTokens>(), Cow::Borrowed(&red_chat));
    assert!(dark_kit.ext::<TimelineTokens>().dark);
    assert!(!light_kit.ext::<TimelineTokens>().dark);

    struct State {
        theme: KitTheme,
        builds: Rc<Cell<u32>>,
        seen_bg: Rc<RefCell<Vec<(Color, bool)>>>,
    }

    let builds = Rc::new(Cell::new(0));
    let seen_bg = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        State { theme: base, builds: builds.clone(), seen_bg: seen_bg.clone() },
        |s: &State, cx: &mut Cx<State>| {
            cx.with_kit(&s.theme, |cx| {
                let kit = cx.kit();
                let chat = kit.ext::<ChatTokens>();
                let is_borrowed = matches!(chat, Cow::Borrowed(_));
                let bg = chat.bubble_bg;
                s.seen_bg.borrow_mut().push((bg, is_borrowed));
                let b = s.builds.clone();
                col().child(memo("chat-card", 0, move || {
                    b.set(b.get() + 1);
                    text("hello").color(bg)
                }))
            })
        },
        (200.0, 80.0),
        Env::new(true, 1.0),
    );

    rt.frame(0.0);
    assert_eq!(builds.get(), 1);
    assert_eq!(seen_bg.borrow().last().copied(), Some((Kit::neutral(true).c.layer_02, false)));

    // Steady frame keeps memo cached.
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(builds.get(), 1);

    // Replacing theme with a `with_ext` theme rebuilds memo and exposes Borrowed override.
    rt.update(move |s, _| s.theme = themed_red);
    rt.frame(2.0 / 60.0);
    assert_eq!(builds.get(), 2);
    assert_eq!(seen_bg.borrow().last().copied(), Some((RED, true)));

    // Swapping to another `with_ext` theme invalidates and updates again.
    rt.update(move |s, _| s.theme = themed_blue);
    rt.frame(3.0 / 60.0);
    assert_eq!(builds.get(), 3);
    assert_eq!(seen_bg.borrow().last().copied(), Some((BLUE, true)));
}

#[test]
fn kit_theme_fixed_preserves_hour_cycle_and_merges_with_text_scale() {
    let env_h12 = KitEnv::new(true).hour_cycle(HourCycle::H12);
    let base = KitTheme::fixed(Kit::neutral(true).with_ext(NonDebugTokens(9)));
    assert_eq!(base.kit(&env_h12).hour_cycle(), HourCycle::H24);
    assert_eq!(base.kit(&env_h12).metrics.hour_cycle, None);

    let custom = ChatTokens {
        bubble_bg: RED,
        bubble_fg: GREEN,
        meta_fg: BLUE,
        bubble_radius: 10.0,
        font_size: 14.0,
    };
    let with_ext = base.with_ext(custom.clone());
    let resolved = with_ext.kit(&env_h12);
    assert_eq!(resolved.hour_cycle(), HourCycle::H24);
    assert_eq!(resolved.metrics.hour_cycle, None);
    assert_eq!(resolved.ext::<ChatTokens>(), Cow::Borrowed(&custom));
    assert_eq!(resolved.ext::<NonDebugTokens>().0, 9);

    // Ordering between `with_ext` and `with_text_scale` preserves both modifiers and H24.
    let ext_then_scale = with_ext.with_text_scale(1.5);
    let scale_then_ext = base.with_text_scale(1.5).with_ext(custom.clone());
    for theme in [&ext_then_scale, &scale_then_ext] {
        let kit = theme.kit(&env_h12);
        assert_eq!(kit.hour_cycle(), HourCycle::H24);
        assert_eq!(kit.metrics.hour_cycle, None);
        assert_eq!(kit.text_scale(), 1.5);
        assert_eq!(kit.ext::<ChatTokens>(), Cow::Borrowed(&custom));
        assert_eq!(kit.ext::<NonDebugTokens>().0, 9);
    }
}

#[test]
fn kit_theme_with_ext_replaces_flat_without_retaining_prior_overrides_or_caches() {
    let probe_a1 = Arc::new(());
    let probe_a2 = Arc::new(());

    // Chained replacement drops the temporary theme and A1 immediately.
    let chained = KitTheme::neutral()
        .with_ext(TrackedTokens(Arc::clone(&probe_a1)))
        .with_ext(TrackedTokens(Arc::clone(&probe_a2)));
    assert_eq!(Arc::strong_count(&probe_a1), 1);
    assert_eq!(Arc::strong_count(&probe_a2), 2);
    assert_eq!(
        Arc::strong_count(&chained.kit(&KitEnv::new(true)).ext_override::<TrackedTokens>().unwrap().0),
        2,
    );
    drop(chained);
    assert_eq!(Arc::strong_count(&probe_a2), 1);

    // Even after populating the first theme's LRU cache, replacing and dropping it frees A1.
    let probe_b1 = Arc::new(());
    let probe_b2 = Arc::new(());
    let first = KitTheme::neutral().with_ext(TrackedTokens(Arc::clone(&probe_b1)));
    drop(first.kit(&KitEnv::new(true)));
    let second = first.with_ext(TrackedTokens(Arc::clone(&probe_b2)));
    drop(first);
    assert_eq!(Arc::strong_count(&probe_b1), 1);
    assert_eq!(Arc::strong_count(&probe_b2), 2);
    drop(second);
    assert_eq!(Arc::strong_count(&probe_b2), 1);
}
