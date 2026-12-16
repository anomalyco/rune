use std::time::Duration;

use super::*;
use crate::states::States;
use crate::{El, Tx, TxHandler, el};

#[test]
fn handlers_closure_heap_bytes_reflects_capture_size_and_deduplicates_shared_rc() {
    let rc_hdr = 2 * std::mem::size_of::<usize>();
    let small_el = el().on_press(|_: &mut ()| {});
    let small = small_el.handlers.get().unwrap();
    assert_eq!(small.closure_heap_bytes(), rc_hdr);
    assert!(small.mid.is_empty(), "hot on_press must not allocate HandlersMid");

    let payload = [42u8; 256];
    let shared = TxHandler::new(move |_: &mut (), _: &mut Tx| {
        std::hint::black_box(payload);
    });
    // Cloned TxHandler across inline + mid slots deduplicates its inner Rc data pointer
    // while keeping HandlersRare unallocated.
    let dedup_el = el().on_press(shared.clone()).on_double_press(shared);
    let dedup = dedup_el.handlers.get().unwrap();
    assert!(!dedup.mid.is_empty(), "on_double_press allocates HandlersMid");
    assert!(dedup.rare.is_empty(), "on_double_press must not allocate HandlersRare");
    let expected_one = rc_hdr + 256;
    assert!(
        dedup.closure_heap_bytes() >= expected_one
            && dedup.closure_heap_bytes() < 2 * expected_one,
        "shared TxHandler must count once, got {}",
        dedup.closure_heap_bytes(),
    );

    // Distinct captures across inline + mid + rare + unsealed keymap action all count without discounting keymap.
    let distinct_el = el()
        .on_press(move |_: &mut ()| {
            std::hint::black_box(payload);
        })
        .on_double_press(move |_: &mut ()| {
            std::hint::black_box(payload);
        })
        .on_paste(move |_: &mut (), _: &str, _: &mut Tx| {
            std::hint::black_box(payload);
        })
        .on_action_id("test.act", move |_: &mut (), _: &mut Tx| {
            std::hint::black_box(payload);
            true
        });
    let distinct = distinct_el.handlers.get().unwrap();
    assert!(distinct.closure_heap_bytes() >= 4 * expected_one);
    let mut seen = HashSet::default();
    let (_, extra) = distinct.seal_heap_bytes(false, false, &mut seen);
    assert!(
        extra >= 3 * (expected_one - SEALED_CLOSURE_BOX_BYTES) + expected_one,
        "unsealed keymap callback must not be discounted by 64 B (got {extra})",
    );
}

#[test]
fn three_tier_handlers_keep_mid_interactive_rows_off_handlers_rare() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160);
        assert!(std::mem::size_of::<Handlers>() <= 128);
        assert!(std::mem::size_of::<HandlersMid>() <= 176);
    }

    let interactive = el()
        .on_press(|_: &mut ()| {})
        .on_double_press(|_: &mut ()| {})
        .on_middle_press(|_: &mut ()| {})
        .on_focus_change(|_: &mut (), _, _| {})
        .on_focus_within_change(|_: &mut (), _, _| {})
        .on_pressing_change(|_: &mut (), _, _| {})
        .on_escape(|_: &mut (), _| {})
        .on_visible(|_: &mut (), _, _| {})
        .hover_delays(Duration::from_millis(100), Duration::from_millis(200))
        .hover_tracks_bounds()
        .wheel_passes_below();
    let h = interactive.handlers.get().expect("mid handlers allocated");
    assert!(!h.mid.is_empty(), "mid callbacks allocate HandlersMid");
    assert!(
        h.rare.is_empty(),
        "mid callbacks must not allocate HandlersRare"
    );

    // `on_layout` and `on_layout_exact` live in `HandlersMid` (never allocating `HandlersRare`
    // in release builds; debug builds only touch `HandlersRare::sites`).
    let mut mid_layout = crate::cold::Cold::<Handlers>::NONE;
    mid_layout.on_layout = Some(Rc::new(|_, _, _| {}));
    mid_layout.on_layout_exact = true;
    assert!(!mid_layout.mid.is_empty(), "on_layout allocates HandlersMid");
    assert!(
        mid_layout.rare.is_empty(),
        "on_layout + on_layout_exact must stay in HandlersMid without allocating HandlersRare"
    );
    let layout_el = el().on_layout(|_: &mut (), _| {});
    let lh = layout_el.handlers.get().expect("on_layout allocates Handlers");
    assert!(!lh.mid.is_empty(), "El::on_layout allocates HandlersMid");
    #[cfg(not(debug_assertions))]
    assert!(
        lh.rare.is_empty(),
        "El::on_layout must not allocate HandlersRare in release builds"
    );

    // Clearers on hot-only elements must never allocate HandlersMid or HandlersRare.
    let hot = el()
        .on_press(|_: &mut ()| {})
        .long_press_delay(Duration::ZERO)
        .modal_click_outside(false)
        .modal_scope("host");
    let hot_h = hot.handlers.get().expect("hot handler allocated");
    assert!(hot_h.mid.is_empty(), "clearers must not allocate HandlersMid");
    assert!(hot_h.rare.is_empty(), "clearers must not allocate HandlersRare");
}

#[test]
fn explicit_group_role_packs_into_role_tag_without_allocating_el_cold() {
    let plain = el();
    assert!(!plain.explicit_group());
    assert_eq!(plain.role_name(), "group");
    assert!(plain.cold.is_empty());

    let grouped = el().role("group");
    assert!(grouped.explicit_group());
    assert_eq!(grouped.role_name(), "group");
    assert!(
        grouped.cold.is_empty(),
        ".role(\"group\") must not allocate ElCold"
    );

    let mut overridden = grouped.role("region");
    assert!(!overridden.explicit_group());
    assert_eq!(overridden.role_name(), "region");
    assert!(overridden.cold.is_empty());

    overridden.set_role("group");
    assert!(overridden.explicit_group());
    assert_eq!(overridden.role_name(), "group");
    assert!(overridden.cold.is_empty());

    // Explicit .role("group") preserves pre-existing role-promotion semantics for on_step/on_press.
    let stepped = el().role("group").on_step(|_: &mut (), _, _| {});
    assert_eq!(stepped.role_name(), "slider");
    assert!(!stepped.explicit_group());

    let stepped_h = el()
        .role("group")
        .on_step_handler(crate::StepHandler::new(|_: &mut (), _, _| {}));
    assert_eq!(stepped_h.role_name(), "slider");
    assert!(!stepped_h.explicit_group());

    let pressed = el().role("group").on_press(|_: &mut ()| {});
    assert_eq!(pressed.role_name(), "button");
    assert!(!pressed.explicit_group());

    let chained = el().role("group").chain_on_press(|_: &mut ()| {});
    assert_eq!(chained.role_name(), "button");
    assert!(!chained.explicit_group());

    // Chaining onto an element that already has a press handler preserves explicit .role("group").
    let kept = el()
        .on_press(|_: &mut ()| {})
        .role("group")
        .chain_on_press(|_: &mut ()| {});
    assert_eq!(kept.role_name(), "group");
    assert!(kept.explicit_group());
}

#[test]
fn states_cast_resolves_app_extra_and_mismatch_with_single_downcast() {
    struct AppState(u32);
    struct StageState(i32);
    struct OtherState;

    let mut app = AppState(7);
    let mut stage = StageState(-3);

    assert_eq!(States::one(&mut app).cast::<AppState>().map(|s| s.0), Some(7));
    assert!(States::one(&mut app).cast::<StageState>().is_none());

    assert_eq!(
        States::two(&mut app, &mut stage).cast::<AppState>().map(|s| s.0),
        Some(7)
    );
    assert_eq!(
        States::two(&mut app, &mut stage).cast::<StageState>().map(|s| s.0),
        Some(-3)
    );
    assert!(States::two(&mut app, &mut stage).cast::<OtherState>().is_none());
}