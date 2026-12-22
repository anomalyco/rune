use bytemuck::Zeroable;
use rune_render_core::damaged::RetainedDamagePolicy;

use super::*;
use crate::render::{Instance, KIND_RECT, NO_CLIP};
use crate::runtime::RuntimeCore;
use crate::window::damage::{Damage, GlyphAtlas, Plan};
use crate::{
    Color, Cx, El, Env, Runtime, ScrollSpec, TextEdit, TextStyle, TouchPhase, col, el, text_input,
};

struct ChatState {
    edit: TextEdit,
}

fn chat_view(s: &ChatState, _: &mut Cx<ChatState>) -> El {
    let mut content = col().w(300.0);
    for i in 0..30usize {
        let fill = if i % 2 == 0 { Color::BLACK } else { Color::WHITE };
        content = content.child(el().key(format!("msg-{i}")).size(300.0, 24.0).fill(fill));
    }
    let list = col()
        .key("messages")
        .size(320.0, 180.0)
        .scroll(ScrollSpec { stick_bottom: true })
        .scroll_edge_fade(16.0)
        .child(content);
    col()
        .key("root")
        .size(320.0, 240.0)
        .fill(Color::BLACK)
        .child(list)
        .child(
            text_input(&s.edit, TextStyle::new(12.0, 400.0).mono())
                .key("composer")
                .label("composer")
                .w(280.0)
                .h(40.0)
                .caret(Color::WHITE, Color::BLACK)
                .caret_blink(false)
                .on_edit(|st: &mut ChatState| &mut st.edit),
        )
}

fn simulate_gpu_upload(core: &mut RuntimeCore) {
    core.text.atlas.dirty = None;
    for p in &mut core.text.atlas.pages {
        p.dirty = None;
    }
    let _ = core.text.atlas.take_fills();
    for p in &mut core.images.pages {
        p.dirty = None;
    }
}

fn rect_instance(rect: [f32; 4], fill: [f32; 4]) -> Instance {
    Instance {
        rect,
        fill,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

#[test]
fn web_gpu_whole_damage_reason_priority_and_apple_tbdr_size_cap() {
    let mut gate = WebGpuDamageGate {
        spatial_whole: true,
        images_changed: true,
        has_surfaces: true,
        compositor_draws_own: true,
        gpu_whole_reason: Some("adapter whole"),
        force_whole_frames: true,
        supports_clear: false,
        size_cap_reason: Some("apple tbdr size"),
        scroll_active: true,
    };
    assert_eq!(web_gpu_whole_damage_reason(gate), Some("spatial"));
    gate.spatial_whole = false;
    assert_eq!(web_gpu_whole_damage_reason(gate), Some("image"));
    gate.images_changed = false;
    assert_eq!(web_gpu_whole_damage_reason(gate), Some("surface"));
    gate.has_surfaces = false;
    assert_eq!(web_gpu_whole_damage_reason(gate), Some("compositor"));
    gate.compositor_draws_own = false;
    assert_eq!(web_gpu_whole_damage_reason(gate), Some("adapter whole"));
    gate.gpu_whole_reason = None;
    assert_eq!(web_gpu_whole_damage_reason(gate), Some("whole frames"));
    gate.force_whole_frames = false;
    assert_eq!(web_gpu_whole_damage_reason(gate), Some("translucent clear"));
    gate.supports_clear = true;
    assert_eq!(web_gpu_whole_damage_reason(gate), Some("apple tbdr size"));
    gate.size_cap_reason = None;
    assert_eq!(web_gpu_whole_damage_reason(gate), Some("scrolling"));
    gate.scroll_active = false;
    assert_eq!(web_gpu_whole_damage_reason(gate), None);

    let apple_cap = |size: (u32, u32), format: rune_gpu::TextureFormat| {
        let policy = RetainedDamagePolicy::AppleTbdr;
        policy.exceeds_cap_for(size, format).then(|| policy.reject_reason(true))
    };
    let fmt = rune_gpu::TextureFormat::Bgra8Unorm;
    // DPR-3 phone viewport (1320x2868 @ 4 Bpp = 15.14 MiB > 8 MiB): always short-circuits.
    let phone_cap = apple_cap((1320, 2868), fmt);
    assert_eq!(phone_cap, Some("apple tbdr size"));
    assert_eq!(
        web_gpu_whole_damage_reason(WebGpuDamageGate {
            supports_clear: true,
            size_cap_reason: phone_cap,
            ..Default::default()
        }),
        Some("apple tbdr size"),
    );
    assert_eq!(
        web_gpu_whole_damage_reason(WebGpuDamageGate {
            supports_clear: true,
            size_cap_reason: phone_cap,
            scroll_active: true,
            ..Default::default()
        }),
        Some("apple tbdr size"),
    );
    // <= 8 MiB targets (exact 8 MiB boundary 2048x1024 and 1280x720) pass through when resting.
    for size in [(2048, 1024), (1280, 720)] {
        let cap = apple_cap(size, fmt);
        assert_eq!(cap, None, "viewport {size:?} must stay within 8 MiB AppleTbdr cap");
        assert_eq!(
            web_gpu_whole_damage_reason(WebGpuDamageGate {
                supports_clear: true,
                size_cap_reason: cap,
                ..Default::default()
            }),
            None,
        );
        assert_eq!(
            web_gpu_whole_damage_reason(WebGpuDamageGate {
                supports_clear: true,
                size_cap_reason: cap,
                scroll_active: true,
                ..Default::default()
            }),
            Some("scrolling"),
        );
    }
}

#[test]
fn web_scroll_damage_active_lifecycle_and_note_whole_partial_recovery() {
    let mut edit = TextEdit::new("hello");
    edit.set_selection(5, 5);
    edit.focused = true;
    let mut rt = Runtime::new(ChatState { edit }, chat_view, (320.0, 240.0), Env::new(true, 1.0));
    rt.window_focus(true);
    rt.frame(0.0);
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    simulate_gpu_upload(rt.core_mut());

    let size = (320u32, 240u32);
    let swap = 1u64;
    let clear = rt.core().clear_color_for([size.0 as f32, size.1 as f32]);
    assert!(crate::render::supports_clear(clear));

    // Resting `stick_bottom` (`ScrollMode::Pinned`) viewport must not report active scroll damage.
    assert!(!rt.core().web_scroll_damage_active());
    assert_eq!(
        web_gpu_whole_damage_reason(WebGpuDamageGate {
            supports_clear: true,
            scroll_active: rt.core().web_scroll_damage_active(),
            ..Default::default()
        }),
        None,
    );

    let mut damage = Damage::default();
    let mut prev = Vec::new();
    let note_whole_frame = |rt: &mut Runtime<ChatState>, damage: &mut Damage, prev: &mut Vec<Instance>| {
        simulate_gpu_upload(rt.core_mut());
        let atlas = GlyphAtlas::of(&rt.core().text.atlas);
        let fade_stops = rt.core().fade_stops();
        damage.note_whole(size, clear, swap, atlas, fade_stops);
        *prev = rt.core().instances.clone();
    };

    // Touch pan downward inside the pinned-at-bottom scroll list (scrolls up away from bottom).
    rt.touch(1, TouchPhase::Started, 160.0, 40.0, 0.0);
    rt.frame(1.0 / 60.0);
    rt.touch(1, TouchPhase::Moved, 160.0, 90.0, 0.016);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().web_scroll_damage_active(), "active touch pan must skip damage diff");
    assert_eq!(
        web_gpu_whole_damage_reason(WebGpuDamageGate {
            supports_clear: true,
            scroll_active: rt.core().web_scroll_damage_active(),
            ..Default::default()
        }),
        Some("scrolling"),
    );
    note_whole_frame(&mut rt, &mut damage, &mut prev);

    rt.touch(1, TouchPhase::Moved, 160.0, 140.0, 0.032);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().web_scroll_damage_active(), "continued touch pan must stay active");
    note_whole_frame(&mut rt, &mut damage, &mut prev);

    // Release with fling velocity -> momentum coast + coast-landing snap tick -> settle.
    rt.touch(1, TouchPhase::Ended, 160.0, 140.0, 0.048);
    let mut coast_frames = 0u32;
    for _ in 0..480 {
        rt.frame(1.0 / 60.0);
        if rt.core().web_scroll_damage_active() {
            coast_frames += 1;
            assert_eq!(
                web_gpu_whole_damage_reason(WebGpuDamageGate {
                    supports_clear: true,
                    scroll_active: true,
                    ..Default::default()
                }),
                Some("scrolling"),
            );
            note_whole_frame(&mut rt, &mut damage, &mut prev);
        } else {
            break;
        }
    }
    assert!(
        coast_frames > 0 && coast_frames < 480,
        "touch release fling must coast and settle cleanly (got {coast_frames} active frames)",
    );
    assert!(!rt.core().web_scroll_damage_active(), "scroll must settle cleanly without motion-gate reset");

    // First post-settle frame recovers directly into `Plan::Part` from `note_whole`'s baseline.
    simulate_gpu_upload(rt.core_mut());
    let settled_plan = damage.plan_with_prefix(
        Some(&prev),
        &rt.core().instances,
        size,
        clear,
        swap,
        GlyphAtlas::of(&rt.core().text.atlas),
        rt.core().fade_stops(),
        true,
        0,
        false,
    );
    assert!(
        matches!(settled_plan, Plan::Part { .. }),
        "expected Plan::Part immediately after note_whole scroll settle, got {settled_plan:?}",
    );
    prev = rt.core().instances.clone();

    // Typing into the focused `text_input` produces localized `Plan::Part` damage.
    rt.update(|s, _| {
        s.edit.focused = true;
        s.edit.insert("e");
    });
    rt.frame(1.0 / 60.0);
    simulate_gpu_upload(rt.core_mut());
    assert!(!rt.core().web_scroll_damage_active());
    let edit_plan = damage.plan_with_prefix(
        Some(&prev),
        &rt.core().instances,
        size,
        clear,
        swap,
        GlyphAtlas::of(&rt.core().text.atlas),
        rt.core().fade_stops(),
        true,
        0,
        false,
    );
    match edit_plan {
        Plan::Part { draw, present } => {
            assert!(!draw.is_empty());
            assert!(!present.is_empty());
        }
        other => panic!("expected localized Plan::Part on focused text_input edit, got {other:?}"),
    }
}

#[test]
fn compositor_draws_own_resets_damage_instead_of_noting_whole_baseline() {
    let size = (400u32, 300u32);
    let clear = [0.06, 0.07, 0.09, 1.0];
    let swap = 1u64;
    let atlas = GlyphAtlas::default();
    let fade_stops = [0.0, 0.0];

    let frame_a = vec![
        rect_instance([0.0, 0.0, 400.0, 300.0], clear),
        rect_instance([20.0, 20.0, 20.0, 20.0], [1.0, 0.0, 0.0, 1.0]),
    ];
    let frame_b = vec![
        rect_instance([0.0, 0.0, 400.0, 300.0], clear),
        rect_instance([20.0, 20.0, 20.0, 20.0], [0.0, 1.0, 0.0, 1.0]),
    ];

    let mut damage = Damage::default();
    // Whole-frame UI draw records baseline via `note_whole` -> next small diff is `Plan::Part`.
    damage.note_whole(size, clear, swap, atlas, fade_stops);
    assert!(damage.current(size, clear, swap));
    assert!(matches!(
        damage.plan_with_prefix(Some(&frame_a), &frame_b, size, clear, swap, atlas, fade_stops, true, 0, false),
        Plan::Part { .. },
    ));

    // When a custom compositor draws directly into the swapchain (`compositor_draws_own`), even if
    // a higher-priority blocker like `images_changed` also fired, `prepare_gpu_frame` resets
    // `damage` so the following UI frame cannot reuse stale pre-compositor pixels.
    assert_eq!(
        web_gpu_whole_damage_reason(WebGpuDamageGate {
            compositor_draws_own: true,
            supports_clear: true,
            ..Default::default()
        }),
        Some("compositor"),
    );
    assert_eq!(
        web_gpu_whole_damage_reason(WebGpuDamageGate {
            images_changed: true,
            compositor_draws_own: true,
            supports_clear: true,
            scroll_active: true,
            ..Default::default()
        }),
        Some("image"),
    );
    damage.reset();
    assert!(!damage.current(size, clear, swap));

    // Runtime `RUNE_WHOLE_FRAMES` opt-out releases resident retained damage before pose-only and
    // pose-arming branches (and is a no-op when disabled or when nothing is retained).
    assert!(!should_release_retained_for_whole_frames(false, false));
    assert!(!should_release_retained_for_whole_frames(false, true));
    assert!(!should_release_retained_for_whole_frames(true, false));
    assert!(should_release_retained_for_whole_frames(true, true));
    assert_eq!(
        damage.plan_with_prefix(Some(&frame_b), &frame_b, size, clear, swap, atlas, fade_stops, true, 0, false),
        Plan::All("new size, colour or swap chain"),
    );
    // Once the whole UI redraw re-seeds `damage`, subsequent small updates resume `Plan::Part`.
    assert!(matches!(
        damage.plan_with_prefix(Some(&frame_b), &frame_a, size, clear, swap, atlas, fade_stops, true, 0, false),
        Plan::Part { .. },
    ));
}

#[test]
fn web_gpu_spatial_whole_guards_resting_scroll_and_retirement() {
    use crate::frame::host_step::spatial_forces_whole_frame;

    let reason = |had: bool, cur: bool, renderer: bool, scroll_active: bool| {
        web_gpu_whole_damage_reason(WebGpuDamageGate {
            spatial_whole: spatial_forces_whole_frame(had, cur, renderer, false),
            supports_clear: true,
            scroll_active,
            ..Default::default()
        })
    };

    // Active, resting (scroll_active == false), just-retired, and renderer-resident non-identity
    // spatial tables must all force a whole frame instead of diffing content-local coordinates.
    assert_eq!(reason(false, true, true, false), Some("spatial"));
    assert_eq!(reason(true, true, true, false), Some("spatial"));
    assert_eq!(reason(true, false, false, false), Some("spatial"));
    assert_eq!(reason(false, false, true, false), Some("spatial"));
    // Once all spatial nodes are back to identity, existing partial/scroll behavior resumes.
    assert_eq!(reason(false, false, false, false), None);
    assert_eq!(reason(false, false, false, true), Some("scrolling"));
}
