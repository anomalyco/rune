#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
use super::*;
use crate::{Cx, El, Env, Runtime, col, el};

#[test]
fn noop_off_axis_and_clamped_web_touch_pan_moves_skip_redraw() {
    use crate::platform::web_math::present::WebFrameTouch;
    use crate::{Color, OverscrollBehavior, ScrollSpec, TouchPhase};

    fn make_view<const RUBBER: bool>(_: &(), _: &mut Cx<()>) -> El {
        let rows = (0..40).map(|i| el().key(format!("r-{i}")).size(320.0, 28.0).fill(Color::BLACK));
        let ov = if RUBBER { OverscrollBehavior::Auto } else { OverscrollBehavior::None };
        col()
            .key("scroll-host")
            .size(320.0, 240.0)
            .scroll(ScrollSpec::default())
            .overscroll_behavior(ov)
            .children(rows)
    }

    let dispatch_move = |rt: &mut Runtime<()>, ft: &mut WebFrameTouch, x: f32, y: f32, t: f64| -> bool {
        let was_select_drag = rt.core().touch_in_select_drag();
        let before = rt.core().touch_pan_pose(1);
        rt.touch(1, TouchPhase::Moved, x, y, t);
        let touch_select_active = rt.core().touch_in_menu() || rt.core().touch_in_select_drag();
        if should_skip_noop_web_touch_move(
            true,
            true,
            before,
            before.and_then(|_| rt.core().touch_pan_pose(1)),
            was_select_drag,
            touch_select_active,
        ) {
            return false;
        }
        ft.mark_scroll();
        true
    };

    // 1. Sideways drag on a vertical-only list: once in Mode::Pan, pure-X moves skip redraw.
    let mut rt = Runtime::new((), make_view::<true>, (320.0, 240.0), Env::default());
    rt.frame(0.0);
    rt.touch(1, TouchPhase::Started, 100.0, 120.0, 0.00);
    rt.frame(0.0);
    // Cross slop sideways so Mode::Pan locks onto the vertical scroller.
    rt.touch(1, TouchPhase::Moved, 124.0, 120.0, 0.01);
    rt.frame(0.0);
    assert!(rt.core().touch_pan_pose(1).is_some(), "expected active vertical pan after slop");
    for step in 1..=5 {
        let mut ft = WebFrameTouch::Untouched;
        let redraw = dispatch_move(&mut rt, &mut ft, 124.0 + step as f32 * 8.0, 120.0, 0.01 + step as f64 * 0.016);
        assert!(!redraw && ft == WebFrameTouch::Untouched, "sideways step {step} must skip redraw");
    }

    // 2. Diagonal/vertical move changes offset and requests a redraw.
    let mut ft = WebFrameTouch::Untouched;
    assert!(dispatch_move(&mut rt, &mut ft, 172.0, 100.0, 0.12));
    assert_eq!(ft, WebFrameTouch::ScrollOnly);
    assert!((rt.scroll_offset_f64("scroll-host").unwrap().1 - 20.0).abs() < 1e-3);

    // 3. Rubber-band move at top edge (`OverscrollBehavior::Auto`) changes offset and redraws.
    let mut rt_rb = Runtime::new((), make_view::<true>, (320.0, 240.0), Env::default());
    rt_rb.frame(0.0);
    rt_rb.touch(1, TouchPhase::Started, 100.0, 120.0, 0.00);
    rt_rb.frame(0.0);
    rt_rb.touch(1, TouchPhase::Moved, 124.0, 120.0, 0.01);
    rt_rb.frame(0.0);
    let mut ft_rb = WebFrameTouch::Untouched;
    assert!(dispatch_move(&mut rt_rb, &mut ft_rb, 124.0, 145.0, 0.03));
    assert_eq!(ft_rb, WebFrameTouch::ScrollOnly);
    assert!(rt_rb.scroll_offset_f64("scroll-host").unwrap().1 < 0.0);
    // Lifting still plans a redraw (touch end is never skipped by `should_skip_noop_web_touch_move`).
    assert!(!should_skip_noop_web_touch_move(false, true, rt_rb.core().touch_pan_pose(1), rt_rb.core().touch_pan_pose(1), false, false));

    // 4. Clamped edge move with `OverscrollBehavior::None` skips redraw while rebasing AnchorShift
    //    so pulling back scrolls immediately on the next opposite-direction move.
    let mut rt_cl = Runtime::new((), make_view::<false>, (320.0, 240.0), Env::default());
    rt_cl.frame(0.0);
    rt_cl.touch(1, TouchPhase::Started, 100.0, 120.0, 0.00);
    rt_cl.frame(0.0);
    rt_cl.touch(1, TouchPhase::Moved, 124.0, 120.0, 0.01);
    rt_cl.frame(0.0);
    let mut ft_cl = WebFrameTouch::Untouched;
    assert!(!dispatch_move(&mut rt_cl, &mut ft_cl, 124.0, 180.0, 0.03));
    assert_eq!(ft_cl, WebFrameTouch::Untouched);
    assert_eq!(rt_cl.scroll_offset_f64("scroll-host").unwrap().1, 0.0);
    assert!(dispatch_move(&mut rt_cl, &mut ft_cl, 124.0, 160.0, 0.05));
    assert_eq!(ft_cl, WebFrameTouch::ScrollOnly);
    assert!((rt_cl.scroll_offset_f64("scroll-host").unwrap().1 - 20.0).abs() < 1e-3);

    // 5. `should_skip_noop_web_touch_move` returns false on any flag or field mismatch.
    let base = rt_cl.core().touch_pan_pose(1).expect("active pan pose");
    assert!(should_skip_noop_web_touch_move(true, true, Some(base), Some(base), false, false));
    assert!(!should_skip_noop_web_touch_move(true, true, None, Some(base), false, false));
    assert!(!should_skip_noop_web_touch_move(true, true, Some(base), None, false, false));
    assert!(!should_skip_noop_web_touch_move(true, false, Some(base), Some(base), false, false));
    assert!(!should_skip_noop_web_touch_move(true, true, Some(base), Some(base), true, false));
    assert!(!should_skip_noop_web_touch_move(true, true, Some(base), Some(base), false, true));
    let mut changed = base;
    changed.offset_bits ^= 1;
    assert!(!should_skip_noop_web_touch_move(true, true, Some(base), Some(changed), false, false));
    let mut changed = base;
    changed.hover_dirty = !base.hover_dirty;
    assert!(!should_skip_noop_web_touch_move(true, true, Some(base), Some(changed), false, false));
    let mut changed = base;
    changed.needs_commit = !base.needs_commit;
    assert!(!should_skip_noop_web_touch_move(true, true, Some(base), Some(changed), false, false));
    let mut changed = base;
    changed.has_press = !base.has_press;
    assert!(!should_skip_noop_web_touch_move(true, true, Some(base), Some(changed), false, false));
    let mut changed = base;
    changed.keyboard_dismiss = !base.keyboard_dismiss;
    assert!(!should_skip_noop_web_touch_move(true, true, Some(base), Some(changed), false, false));
    let mut changed = base;
    changed.scroll_active = !base.scroll_active;
    assert!(!should_skip_noop_web_touch_move(true, true, Some(base), Some(changed), false, false));
    let mut changed = base;
    changed.pending_pose = !base.pending_pose;
    assert!(!should_skip_noop_web_touch_move(true, true, Some(base), Some(changed), false, false));
    let mut changed = base;
    changed.scene_mutation_gen += 1;
    assert!(!should_skip_noop_web_touch_move(true, true, Some(base), Some(changed), false, false));
    let mut changed = base;
    changed.touch_seq += 1;
    assert!(!should_skip_noop_web_touch_move(true, true, Some(base), Some(changed), false, false));
    let mut changed = base;
    changed.store_active_len += 1;
    assert!(!should_skip_noop_web_touch_move(true, true, Some(base), Some(changed), false, false));
    let mut changed = base;
    changed.horizontal = !base.horizontal;
    assert!(!should_skip_noop_web_touch_move(true, true, Some(base), Some(changed), false, false));
    let mut changed = base;
    changed.scroll = rune_motion::NodeId(base.scroll.0.wrapping_add(1));
    assert!(!should_skip_noop_web_touch_move(true, true, Some(base), Some(changed), false, false));
}
