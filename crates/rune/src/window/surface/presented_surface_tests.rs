//! Surface-state, independent paint state, compositor-mark, pointer-capture, and resting app-wake
//! eligibility tests for [`Presented`].

use super::*;
use crate::{Color, Cx, El, Env, Runtime, col, el};

fn config() -> rune_gpu::SurfaceConfiguration {
    rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        format: rune_gpu::TextureFormat::Bgra8UnormSrgb,
        width: 400,
        height: 200,
        present_mode: rune_gpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency: 2,
        alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: Default::default(),
    }
}

const SHADER_TEST_WGSL: &str = r#"
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let c = rune_sample_srgb(in.uv);
    return rune_from_srgb(vec4<f32>(1.0 - c.rgb, c.a));
}
"#;

#[test]
fn presented_rejects_same_instances_with_new_swap_alpha_corners_pixels_shader_fade_or_callbacks() {
    struct GuardState {
        px: crate::Pixels,
        fade_alt: bool,
        clocked_shader: bool,
        static_shader: Option<f32>,
        mask_alpha: Option<f32>,
        motion_dx: f32,
        mark: u32,
    }

    fn view(s: &GuardState, _: &mut Cx<GuardState>) -> El {
        let stops: &[(f32, f32)] = if s.fade_alt {
            &[(0.25, 0.40), (0.5, 0.70), (0.75, 0.90)]
        } else {
            &[(0.25, 0.16), (0.5, 0.50), (0.75, 0.84)]
        };
        let mut root = col()
            .key("root")
            .size(200.0, 120.0)
            .child(el().key("img").size(16.0, 16.0).pixels(&s.px).mark(s.mark))
            .child(
                col()
                    .key("fade-list")
                    .size(160.0, 32.0)
                    .scroll(crate::ScrollSpec::default())
                    .scroll_fade(crate::ScrollFade::feather(16.0).stops(stops))
                    .child(el().key("fade-row").size(160.0, 64.0).fill(Color::WHITE)),
            );
        if s.clocked_shader {
            root = root.child(
                el().key("clocked-sh")
                    .size(24.0, 24.0)
                    .fill(Color::WHITE)
                    .shader(crate::ElementShader::new(SHADER_TEST_WGSL).with_clock()),
            );
        } else if let Some(u) = s.static_shader {
            root = root.child(
                el().key("static-sh")
                    .size(24.0, 24.0)
                    .fill(Color::WHITE)
                    .shader(crate::ElementShader::new(SHADER_TEST_WGSL).uniform_f32(u)),
            );
        }
        if let Some(a) = s.mask_alpha {
            root = root.child(
                el().key("masked")
                    .size(24.0, 24.0)
                    .fill(Color::WHITE)
                    .mask_linear(0.0, [(0.0, a), (1.0, 1.0)]),
            );
        }
        if s.motion_dx > 0.0 {
            root = root.child(
                el().key("blurred")
                    .size(24.0, 24.0)
                    .fill(Color::WHITE)
                    .motion_blur(crate::MotionBlur::shutter(s.motion_dx, 0.0)),
            );
        }
        root
    }

    let red = [255u8, 0, 0, 255].repeat(16 * 16);
    let px = crate::Pixels::from_rgba(16, 16, red);
    let mut rt = Runtime::new(
        GuardState {
            px: px.clone(),
            fade_alt: false,
            clocked_shader: false,
            static_shader: None,
            mask_alpha: None,
            motion_dx: 0.0,
            mark: 0,
        },
        view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.core_mut().track_marks = true;
    rt.set_live_visible(true);
    rt.frame(0.0);
    for p in 0..rt.core().images.pages.len() {
        rt.core_mut()
            .images
            .drain_page_uploads(p, false, |_, _, _, _, _| {});
    }

    let cfg = config();
    let surf1 = PresentedSurface {
        swap: 1,
        has_alpha: false,
        corners: 0.0,
    };
    let mut presented = None;
    Presented::record_surface(&mut presented, rt.core(), &cfg, surf1, false);
    assert!(
        presented
            .as_ref()
            .unwrap()
            .unchanged_surface(rt.core(), &cfg, surf1, false, None)
    );

    // 1. Same-sized, same-format new swap generation MUST draw.
    let surf2 = PresentedSurface { swap: 2, ..surf1 };
    assert!(
        !presented
            .as_ref()
            .unwrap()
            .same_surface(rt.core(), &cfg, surf2),
        "new swap gen must draw"
    );
    assert!(
        !presented
            .as_ref()
            .unwrap()
            .unchanged_surface(rt.core(), &cfg, surf2, false, None)
    );

    // 2. Changed alpha_mode, straight-alpha pass, or Wayland CSD corner radius MUST draw.
    let mut pre_cfg = cfg.clone();
    pre_cfg.alpha_mode = rune_gpu::CompositeAlphaMode::PreMultiplied;
    assert!(
        !presented
            .as_ref()
            .unwrap()
            .same_surface(rt.core(), &pre_cfg, surf1),
        "alpha_mode change must draw"
    );
    assert!(
        !presented.as_ref().unwrap().same_surface(
            rt.core(),
            &cfg,
            PresentedSurface {
                has_alpha: true,
                ..surf1
            }
        ),
        "straight-alpha pass change must draw",
    );
    assert!(
        !presented.as_ref().unwrap().same_surface(
            rt.core(),
            &cfg,
            PresentedSurface {
                corners: 12.0,
                ..surf1
            }
        ),
        "CSD corner radius change must draw",
    );
    assert!(
        presented.as_ref().unwrap().same_surface(
            rt.core(),
            &cfg,
            PresentedSurface {
                corners: -0.0,
                ..surf1
            }
        ),
        "signed zero corner radius normalizes identically",
    );

    // 3. Mutated Pixels (even BEFORE build/refresh runs) MUST draw via all_shown_current().
    let green = [0u8, 255, 0, 255].repeat(16 * 16);
    px.set(16, 16, green);
    assert!(
        !presented
            .as_ref()
            .unwrap()
            .same_surface(rt.core(), &cfg, surf1),
        "mutated Pixels with identical instances must draw",
    );
    rt.frame(0.0);
    // Still dirty on page before upload drain -> MUST draw!
    assert!(
        !presented
            .as_ref()
            .unwrap()
            .same_surface(rt.core(), &cfg, surf1),
        "dirty image page must draw",
    );
    for p in 0..rt.core().images.pages.len() {
        rt.core_mut()
            .images
            .drain_page_uploads(p, false, |_, _, _, _, _| {});
    }
    Presented::record_surface(&mut presented, rt.core(), &cfg, surf1, false);
    assert!(
        presented
            .as_ref()
            .unwrap()
            .unchanged_surface(rt.core(), &cfg, surf1, false, None)
    );

    // 4. Pending frame capture, subtree capture, and after_presented callbacks MUST draw.
    rt.update(|_, tx| {
        tx.capture_frame(|_: &mut GuardState, _, _| {});
    });
    assert!(
        !presented
            .as_ref()
            .unwrap()
            .unchanged_surface(rt.core(), &cfg, surf1, false, None)
    );
    assert!(!rt.core_mut().take_frame_captures().is_empty());
    assert!(
        presented
            .as_ref()
            .unwrap()
            .unchanged_surface(rt.core(), &cfg, surf1, false, None)
    );

    rt.update(|_, tx| {
        tx.capture_subtree("root", |_: &mut GuardState, _, _| {});
    });
    assert!(
        !presented
            .as_ref()
            .unwrap()
            .unchanged_surface(rt.core(), &cfg, surf1, false, None)
    );
    assert!(!rt.core_mut().take_subtree_captures().is_empty());
    assert!(
        presented
            .as_ref()
            .unwrap()
            .unchanged_surface(rt.core(), &cfg, surf1, false, None)
    );

    rt.update(|_, tx| {
        tx.after_presented(|_: &mut GuardState, _, _| {});
    });
    assert!(
        !presented
            .as_ref()
            .unwrap()
            .unchanged_surface(rt.core(), &cfg, surf1, false, None)
    );
    assert!(!rt.core_mut().take_after_presented().is_empty());
    assert!(
        presented
            .as_ref()
            .unwrap()
            .unchanged_surface(rt.core(), &cfg, surf1, false, None)
    );

    // 5. Independent paint state: changing ScrollFade::stops with byte-identical instances MUST draw.
    let before_inst = bytemuck::cast_slice::<_, u8>(&rt.instances).to_vec();
    let before_stops = rt.fade_stops();
    rt.update(|s, tx| {
        s.fade_alt = true;
        tx.instant();
    });
    rt.frame(0.0);
    assert_ne!(
        rt.fade_stops(),
        before_stops,
        "ScrollFade::stops must update global fade_stops"
    );
    assert_eq!(
        bytemuck::cast_slice::<_, u8>(&rt.instances),
        before_inst.as_slice(),
        "instances remain byte-identical"
    );
    assert!(
        !presented
            .as_ref()
            .unwrap()
            .same_surface(rt.core(), &cfg, surf1),
        "changed fade_stops with byte-identical instances must draw",
    );
    Presented::record_surface(&mut presented, rt.core(), &cfg, surf1, false);
    assert!(
        presented
            .as_ref()
            .unwrap()
            .same_surface(rt.core(), &cfg, surf1)
    );

    // 6. Changing ONLY El::mark with byte-identical instances MUST fail closed both pre- and post-probe.
    let before_mark_inst = bytemuck::cast_slice::<_, u8>(&rt.instances).to_vec();
    rt.update(|s, tx| {
        s.mark = 7;
        tx.instant();
    });
    rt.frame(0.0);
    assert!(rt.core().paint.has_compositor_markers());
    assert_eq!(
        bytemuck::cast_slice::<_, u8>(&rt.instances),
        before_mark_inst.as_slice()
    );
    assert!(
        !presented
            .as_ref()
            .unwrap()
            .same_surface(rt.core(), &cfg, surf1),
        "adding El::mark with identical instances must fail closed post-probe",
    );
    // Recording a marked frame marks the snapshot ineligible pre-probe too, even if mark is later removed.
    Presented::record_surface(&mut presented, rt.core(), &cfg, surf1, false);
    #[cfg(not(target_arch = "wasm32"))]
    assert!(
        !presented.as_ref().unwrap().matches_surface(surf1),
        "marked snapshot must fail closed pre-probe"
    );
    assert!(
        !presented
            .as_ref()
            .unwrap()
            .same_surface(rt.core(), &cfg, surf1)
    );
    rt.update(|s, tx| {
        s.mark = 0;
        tx.instant();
    });
    rt.frame(0.0);
    assert!(!rt.core().paint.has_compositor_markers());
    assert!(
        !presented
            .as_ref()
            .unwrap()
            .same_surface(rt.core(), &cfg, surf1),
        "removing El::mark from previously marked frame must still draw",
    );
    Presented::record_surface(&mut presented, rt.core(), &cfg, surf1, false);
    assert!(
        presented
            .as_ref()
            .unwrap()
            .same_surface(rt.core(), &cfg, surf1)
    );

    // 7. Clocked El::shader MUST NEVER match unchanged, even if instances match and animating=false.
    rt.update(|s, tx| {
        s.clocked_shader = true;
        tx.instant();
    });
    rt.frame(0.0);
    assert!(rt.core().paint.shader_clocks_active());
    Presented::record_surface(&mut presented, rt.core(), &cfg, surf1, false);
    assert!(
        !presented
            .as_ref()
            .unwrap()
            .same_surface(rt.core(), &cfg, surf1),
        "clocked shader must never count as same",
    );
    assert!(
        !presented
            .as_ref()
            .unwrap()
            .unchanged_surface(rt.core(), &cfg, surf1, false, None),
        "clocked shader must never skip present",
    );

    // 8. Static El::shader uniform, LayerMaskDraw, and LayerMotionBlurDraw changes MUST draw.
    rt.update(|s, tx| {
        s.clocked_shader = false;
        s.static_shader = Some(0.25);
        s.mask_alpha = Some(0.1);
        s.motion_dx = 8.0;
        tx.instant();
    });
    rt.frame(0.0);
    assert_eq!(rt.core().element_shaders().len(), 1);
    assert_eq!(rt.core().layer_masks().len(), 1);
    assert_eq!(rt.core().layer_motion_blurs().len(), 1);
    Presented::record_surface(&mut presented, rt.core(), &cfg, surf1, false);
    assert!(
        presented
            .as_ref()
            .unwrap()
            .same_surface(rt.core(), &cfg, surf1)
    );

    rt.update(|s, tx| {
        s.static_shader = Some(0.75);
        tx.instant();
    });
    rt.frame(0.0);
    assert!(
        !presented
            .as_ref()
            .unwrap()
            .same_surface(rt.core(), &cfg, surf1),
        "static shader uniform change must draw"
    );
    Presented::record_surface(&mut presented, rt.core(), &cfg, surf1, false);

    rt.update(|s, tx| {
        s.mask_alpha = Some(0.5);
        tx.instant();
    });
    rt.frame(0.0);
    assert!(
        !presented
            .as_ref()
            .unwrap()
            .same_surface(rt.core(), &cfg, surf1),
        "layer mask change must draw"
    );
    Presented::record_surface(&mut presented, rt.core(), &cfg, surf1, false);

    rt.update(|s, tx| {
        s.motion_dx = 16.0;
        tx.instant();
    });
    rt.frame(0.0);
    assert!(
        !presented
            .as_ref()
            .unwrap()
            .same_surface(rt.core(), &cfg, surf1),
        "motion blur change must draw"
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn resting_app_runtime_eligible_fails_closed_for_native_effects_retained_capture_marks_and_passive_rev()
 {
    #[cfg(feature = "native-surface")]
    use crate::native_surface::{NativeSurface, SurfaceFit, synthetic};
    use std::cell::Cell;
    use std::rc::Rc;

    struct St {
        #[cfg(feature = "native-surface")]
        surface: Option<NativeSurface>,
        native_view: Option<crate::NativeView>,
        material: bool,
        shader: bool,
        mask: bool,
        motion_blur: bool,
        mark: u32,
        passive_rev: Option<Rc<Cell<u64>>>,
    }

    fn view(s: &St, _: &mut Cx<St>) -> El {
        let mut root = col()
            .key("root")
            .size(160.0, 100.0)
            .fill(Color::BLACK)
            .child(
                el().key("btn")
                    .size(60.0, 30.0)
                    .fill(Color::WHITE)
                    .mark(s.mark)
                    .on_press(|_: &mut St| {}),
            );
        #[cfg(feature = "native-surface")]
        if let Some(surf) = &s.surface {
            root = root.child(
                el().key("surf")
                    .size(40.0, 40.0)
                    .native_surface(surf, SurfaceFit::Fit),
            );
        }
        if let Some(nv) = &s.native_view {
            root = root.child(el().key("nv").size(40.0, 40.0).native_view(nv));
        }
        if s.material {
            root = root.child(
                el().key("mat")
                    .size(40.0, 40.0)
                    .system_material(crate::SystemMaterial::Glass),
            );
        }
        if s.shader {
            root = root.child(
                el().key("sh")
                    .size(40.0, 40.0)
                    .fill(Color::WHITE)
                    .shader(crate::ElementShader::new(SHADER_TEST_WGSL)),
            );
        }
        if s.mask {
            root = root.child(
                el().key("msk")
                    .size(40.0, 40.0)
                    .fill(Color::WHITE)
                    .mask_linear(0.0, [(0.0, 0.0), (1.0, 1.0)]),
            );
        }
        if s.motion_blur {
            root = root.child(
                el().key("mb")
                    .size(40.0, 40.0)
                    .fill(Color::WHITE)
                    .motion_blur(crate::MotionBlur::shutter(6.0, 0.0)),
            );
        }
        if let Some(rev) = &s.passive_rev {
            let rev_c = Rc::clone(rev);
            root = root.child(el().key("pas").size(40.0, 20.0).shape_with_rev(
                Rc::clone(rev),
                move |_, _, shape| {
                    let w = (rev_c.get() as f32 + 1.0) * 4.0;
                    shape.rect([0.0, 0.0, w, 10.0], Color::WHITE)
                },
            ));
        }
        root
    }

    let make = |s: St, track_marks: bool| {
        let mut rt = Runtime::new(s, view, (160.0, 100.0), Env::new(true, 1.0));
        rt.core_mut().track_marks = track_marks;
        rt.set_live_visible(true);
        rt.frame(0.0);
        rt
    };

    let base = || St {
        #[cfg(feature = "native-surface")]
        surface: None,
        native_view: None,
        material: false,
        shader: false,
        mask: false,
        motion_blur: false,
        mark: 0,
        passive_rev: None,
    };

    // Clean resting UI is eligible.
    let mut clean = make(base(), false);
    assert!(resting_app_runtime_eligible(clean.core()));

    // Not live_visible -> ineligible.
    clean.set_live_visible(false);
    assert!(!resting_app_runtime_eligible(clean.core()));
    clean.set_live_visible(true);
    assert!(resting_app_runtime_eligible(clean.core()));

    // Ongoing pointer capture (even with ZERO queued input after draining a frame) -> ineligible!
    clean.pointer_move(10.0, 10.0);
    clean.pointer_down(10.0, 10.0);
    clean.frame(0.0);
    assert!(clean.core().pointer_captured());
    assert!(!clean.core().has_pending_input());
    assert!(
        !resting_app_runtime_eligible(clean.core()),
        "ongoing pointer capture must fail closed"
    );
    clean.pointer_up(10.0, 10.0);
    clean.frame(0.0);
    assert!(!clean.core().pointer_captured());
    assert!(
        resting_app_runtime_eligible(clean.core()),
        "releasing capture restores eligibility"
    );

    // Queued input -> ineligible.
    clean.update(|_, tx| {
        tx.send_key(crate::KeyEvent {
            key: crate::Key::Tab,
            mods: crate::Mods::default(),
        })
    });
    assert!(!resting_app_runtime_eligible(clean.core()));

    // Push-driven non-video NativeSurface stays eligible; pull-driven video surface fails closed.
    #[cfg(feature = "native-surface")]
    {
        let surf = NativeSurface::new();
        surf.push_bytes(synthetic(8, 8, 1), 1).unwrap();
        assert!(
            resting_app_runtime_eligible(
                make(
                    St {
                        surface: Some(surf),
                        ..base()
                    },
                    false
                )
                .core()
            ),
            "push-driven non-video NativeSurface must stay resting_app_runtime_eligible"
        );

        #[cfg(feature = "media")]
        {
            let player = crate::Player::file("missing.mp4");
            assert!(
                !resting_app_runtime_eligible(
                    make(
                        St {
                            surface: Some(player.surface().clone()),
                            ..base()
                        },
                        false
                    )
                    .core()
                ),
                "pull-driven video NativeSurface must fail closed"
            );
        }
    }
    assert!(!resting_app_runtime_eligible(
        make(
            St {
                native_view: Some(crate::NativeView::new()),
                ..base()
            },
            false
        )
        .core()
    ));
    assert!(!resting_app_runtime_eligible(
        make(
            St {
                material: true,
                ..base()
            },
            false
        )
        .core()
    ));
    assert!(!resting_app_runtime_eligible(
        make(
            St {
                shader: true,
                ..base()
            },
            false
        )
        .core()
    ));
    assert!(!resting_app_runtime_eligible(
        make(
            St {
                mask: true,
                ..base()
            },
            false
        )
        .core()
    ));
    assert!(!resting_app_runtime_eligible(
        make(
            St {
                motion_blur: true,
                ..base()
            },
            false
        )
        .core()
    ));
    assert!(
        !resting_app_runtime_eligible(make(St { mark: 3, ..base() }, true).core()),
        "compositor mark must fail closed"
    );

    // Clean passive rev is eligible until bumped; bumping it immediately fails closed.
    let rev = Rc::new(Cell::new(1u64));
    let pas = make(
        St {
            passive_rev: Some(Rc::clone(&rev)),
            ..base()
        },
        false,
    );
    assert!(resting_app_runtime_eligible(pas.core()));
    rev.set(2);
    assert!(
        !resting_app_runtime_eligible(pas.core()),
        "dirty passive shape rev must fail closed"
    );
}
#[cfg(any(
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )
))]
#[test]
fn active_desktop_backend_records_moving_presentations() {
    // Exercise the same platform policy as the GPU host, without a test-build override.
    assert!(Presented::should_record_settle(
        true,
        false,
        Presented::records_active_ticks(false)
    ));
    assert!(!Presented::should_record_settle(
        true,
        false,
        Presented::records_active_ticks(true)
    ));
}

#[cfg(all(not(target_arch = "wasm32"), feature = "native-surface"))]
#[test]
fn presented_surface_revision_bump_never_reports_unchanged_after_idle_build_skip() {
    use crate::native_surface::{NativeSurface, SurfaceFit, synthetic};

    fn view(surf: &NativeSurface, _: &mut Cx<NativeSurface>) -> El {
        col()
            .key("root")
            .size(160.0, 100.0)
            .fill(Color::BLACK)
            .child(
                el().key("surf")
                    .size(80.0, 60.0)
                    .native_surface(surf, SurfaceFit::Fit),
            )
    }

    let surf = NativeSurface::new();
    surf.push_bytes(synthetic(8, 8, 1), 1).unwrap();
    let mut rt = Runtime::new(surf.clone(), view, (160.0, 100.0), Env::new(true, 1.0));
    rt.set_live_visible(true);
    rt.frame(0.0);
    assert_eq!(rt.surfaces.len(), 1);
    assert!(resting_app_runtime_eligible(rt.core()));

    let cfg = config();
    let mut presented = None;
    Presented::record_core(&mut presented, rt.core(), &cfg, false);

    // Quiet frame skips full build() AND stays unchanged while surface revision is constant.
    let paints0 = rt.core().paint_count();
    let skips0 = rt.core().idle_skip_counts().0;
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().paint_count(), paints0);
    assert_eq!(rt.core().idle_skip_counts().0, skips0 + 1);
    let p = presented.as_ref().unwrap();
    assert!(p.same(&rt, &cfg));
    assert!(p.unchanged_core(rt.core(), &cfg, false, None));
    assert!(p.unchanged_tick_core(rt.core(), &cfg));

    // Pushing a new frame bumps SurfaceStamp::revision: even if idle paint skips build(),
    // Presented must report changed so the new browser/office frame is presented.
    surf.push_bytes(synthetic(8, 8, 9), 2).unwrap();
    rt.frame(1.0 / 60.0);
    let p = presented.as_ref().unwrap();
    assert!(
        !p.same(&rt, &cfg),
        "surface revision bump must invalidate Presented::same"
    );
    assert!(
        !p.unchanged_core(rt.core(), &cfg, false, None),
        "surface revision bump must never report Presented::unchanged"
    );
    assert!(
        !p.unchanged_tick_core(rt.core(), &cfg),
        "surface revision bump must never report Presented::unchanged_tick"
    );

    // After presenting and re-recording revision 2, subsequent quiet frames report unchanged again.
    Presented::record_core(&mut presented, rt.core(), &cfg, false);
    assert!(
        presented
            .as_ref()
            .unwrap()
            .unchanged_core(rt.core(), &cfg, false, None)
    );
}

#[cfg(all(not(target_arch = "wasm32"), feature = "native-surface"))]
#[test]
fn presented_settle_invalidates_when_surface_frame_pushed_between_latch_and_settle() {
    use crate::native_surface::{NativeSurface, SurfaceFit, synthetic};

    fn view(surf: &NativeSurface, _: &mut Cx<NativeSurface>) -> El {
        col()
            .key("root")
            .size(160.0, 100.0)
            .fill(Color::BLACK)
            .child(
                el().key("surf")
                    .size(80.0, 60.0)
                    .native_surface(surf, SurfaceFit::Fit),
            )
    }

    let surf = NativeSurface::new();
    surf.push_bytes(synthetic(8, 8, 1), 1).unwrap();
    let mut rt = Runtime::new(surf.clone(), view, (160.0, 100.0), Env::new(true, 1.0));
    rt.set_live_visible(true);
    rt.frame(0.0);
    let cfg = config();
    let ps = PresentedSurface {
        swap: 1,
        has_alpha: false,
        corners: 0.0,
    };

    // Baseline: frame A (rev 1) captured, rendered, and settled cleanly.
    let mut pre_revs = Vec::new();
    let mut presented = None;
    Presented::capture_surface_revisions(rt.core(), &mut pre_revs);
    let adv0 = Presented::surface_revisions_advanced(rt.core(), &pre_revs);
    assert!(!adv0);
    assert!(Presented::settle_with_policy(
        &mut presented,
        rt.core(),
        &cfg,
        ps,
        adv0,
        None,
        !adv0,
        false,
        true,
    ));
    assert!(Presented::is_valid(&presented));

    // Race: capture pre-prepare rev (still frame A), then frame B arrives BEFORE settle runs.
    Presented::capture_surface_revisions(rt.core(), &mut pre_revs);
    surf.push_bytes(synthetic(8, 8, 9), 2).unwrap();
    let adv1 = Presented::surface_revisions_advanced(rt.core(), &pre_revs);
    assert!(
        adv1,
        "surface_revisions_advanced must detect frame B pushed between latch and settle"
    );
    let idle = Presented::settle_with_policy(
        &mut presented,
        rt.core(),
        &cfg,
        ps,
        adv1,
        None,
        !adv1,
        false,
        true,
    );
    assert!(
        !idle,
        "surface advancing between latch and settle must stay non-idle so frame B redraws"
    );
    assert!(
        !Presented::is_valid(&presented) && !Presented::has_shown(&presented),
        "Presented must invalidate instead of recording unrendered frame B as already shown"
    );
    let p = presented.as_ref().unwrap();
    assert!(!p.unchanged_surface(rt.core(), &cfg, ps, false, None));
    assert!(!p.unchanged_tick_surface(rt.core(), &cfg, ps));

    // Follow-up frame latches and settles frame B cleanly; quiet wakes then report unchanged.
    Presented::capture_surface_revisions(rt.core(), &mut pre_revs);
    let adv2 = Presented::surface_revisions_advanced(rt.core(), &pre_revs);
    assert!(!adv2);
    let idle_after = Presented::settle_with_policy(
        &mut presented,
        rt.core(),
        &cfg,
        ps,
        adv2,
        None,
        !adv2,
        false,
        true,
    );
    assert!(idle_after);
    assert!(Presented::is_valid(&presented));
    assert!(
        presented
            .as_ref()
            .unwrap()
            .unchanged_surface(rt.core(), &cfg, ps, false, None)
    );

    // TOCTOU race: pre-settle check passes (still frame B), then frame C lands before
    // `settle_with_policy` reads the live surface stamp. Re-checking after recording must detect
    // frame C and invalidate the snapshot so the wake does not skip it as unchanged.
    Presented::capture_surface_revisions(rt.core(), &mut pre_revs);
    let adv_before = Presented::surface_revisions_advanced(rt.core(), &pre_revs);
    assert!(!adv_before);
    surf.push_bytes(synthetic(8, 8, 13), 3).unwrap();
    let mut idle_race = Presented::settle_with_policy(
        &mut presented,
        rt.core(),
        &cfg,
        ps,
        adv_before,
        None,
        !adv_before,
        false,
        true,
    );
    if !adv_before && Presented::surface_revisions_advanced(rt.core(), &pre_revs) {
        Presented::invalidate(&mut presented);
        idle_race = false;
    }
    assert!(!idle_race);
    assert!(!Presented::is_valid(&presented) && !Presented::has_shown(&presented));
    let p = presented.as_ref().unwrap();
    assert!(!p.unchanged_surface(rt.core(), &cfg, ps, false, None));
    assert!(!p.unchanged_tick_surface(rt.core(), &cfg, ps));
}
