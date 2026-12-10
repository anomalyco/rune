//! A child with its own entrance (scale, offset, reveal, or delay) plays it even when its parent
//! mounts in the same animated commit, while plain default fades still ride their entering
//! ancestor so nested fades do not multiply.
use rune::runtime::Runtime;
use rune::{Cx, El, Env, Transition, col, el};

#[derive(Default)]
struct PopoverState {
    open: bool,
    plain_child: bool,
}

fn popover_view(s: &PopoverState, _: &mut Cx<PopoverState>) -> El {
    let mut root = col().key("root").w_full().h_full();
    if s.open {
        let inner = el().key("label").size(40.0, 20.0);
        let mut card = el().key("card").size(100.0, 100.0).child(inner);
        if !s.plain_child {
            card = card.transition(Transition::scale(0.9).combined(Transition::opacity()));
        }
        // Wrapper keeps the default `Transition::opacity()`.
        root = root.child(el().key("wrap").w_full().h_full().child(card));
    }
    root
}

fn find(rt: &Runtime<PopoverState>, key: &str) -> Option<rune::runtime::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
}

#[test]
fn child_scale_entrance_plays_under_new_parent_without_doubling_fade() {
    let mut rt = Runtime::new(PopoverState::default(), popover_view, (400.0, 400.0), Env::new(true, 1.0));
    rt.frame(1.0 / 60.0);

    rt.update(|s, tx| {
        tx.animated();
        s.open = true;
    });
    rt.frame(1.0 / 60.0);

    let wrap = find(&rt, "wrap").expect("wrap mounted");
    let card = find(&rt, "card").expect("card mounted");
    let label = find(&rt, "label").expect("label mounted");

    assert!(wrap.opacity > 0.0 && wrap.opacity < 0.5, "wrap fading in: {}", wrap.opacity);
    assert!(card.scale > 0.9 && card.scale < 1.0, "card plays its own scale entrance: {}", card.scale);
    assert!(
        (card.opacity - wrap.opacity).abs() < 1e-3,
        "card shares wrap's fade instead of multiplying ({} vs {})",
        card.opacity,
        wrap.opacity,
    );
    assert!(
        (label.opacity - wrap.opacity).abs() < 1e-3,
        "plain grandchild rides card without multiplying fade ({} vs {})",
        label.opacity,
        wrap.opacity,
    );

    // Settle completely.
    for _ in 0..90 {
        rt.frame(1.0 / 60.0);
    }
    let card = find(&rt, "card").expect("card settled");
    assert!((card.scale - 1.0).abs() < 1e-4, "settled scale {}", card.scale);
    assert!((card.opacity - 1.0).abs() < 1e-4, "settled opacity {}", card.opacity);

    // Nested exit: removing the parent fades and unmounts the entire subtree cleanly.
    rt.update(|s, tx| {
        tx.animated();
        s.open = false;
    });
    rt.frame(1.0 / 60.0);
    let exiting_wrap = find(&rt, "wrap").expect("wrap exiting");
    assert!(exiting_wrap.exiting);
    for _ in 0..90 {
        rt.frame(1.0 / 60.0);
    }
    assert!(find(&rt, "wrap").is_none(), "wrap unmounted");
    assert!(find(&rt, "card").is_none(), "card unmounted with parent");
    assert!(find(&rt, "label").is_none(), "label unmounted with parent");
}

#[test]
fn parent_only_entrance_keeps_plain_child_riding() {
    let mut rt = Runtime::new(
        PopoverState { open: false, plain_child: true },
        popover_view,
        (400.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(1.0 / 60.0);

    rt.update(|s, tx| {
        tx.animated();
        s.open = true;
    });
    rt.frame(1.0 / 60.0);

    let wrap = find(&rt, "wrap").expect("wrap mounted");
    let card = find(&rt, "card").expect("plain card mounted");
    assert!(wrap.opacity > 0.0 && wrap.opacity < 0.5, "wrap fading in: {}", wrap.opacity);
    assert_eq!(card.scale, 1.0);
    assert!(
        (card.opacity - wrap.opacity).abs() < 1e-3,
        "plain child rides wrap's fade ({} vs {})",
        card.opacity,
        wrap.opacity,
    );
}

#[test]
fn reduced_motion_suppresses_child_scale_under_new_parent_without_doubling_fade() {
    let mut rt = Runtime::new(PopoverState::default(), popover_view, (400.0, 400.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(true);
    rt.frame(1.0 / 60.0);

    rt.update(|s, tx| {
        tx.animated();
        s.open = true;
    });
    rt.frame(0.05);

    let wrap = find(&rt, "wrap").expect("wrap mounted");
    let card = find(&rt, "card").expect("card mounted");
    assert!(wrap.opacity > 0.0 && wrap.opacity < 1.0, "wrap crossfading under Reduce Motion: {}", wrap.opacity);
    assert_eq!(card.scale, 1.0, "scale is suppressed under Reduce Motion");
    assert!(
        (card.opacity - wrap.opacity).abs() < 1e-3,
        "single Reduce Motion crossfade without doubling ({} vs {})",
        card.opacity,
        wrap.opacity,
    );

    rt.frame(0.25);
    let settled = find(&rt, "card").expect("card settled");
    assert_eq!(settled.scale, 1.0);
    assert!((settled.opacity - 1.0).abs() < 1e-4);
}
