use super::*;

#[test]
fn lifecycle_full_open_reposition_and_ordered_teardown() {
    let mut state = PanelLifecycle::Closed;
    assert!(state.is_closed());

    // Closed -> Opening
    let eff: Vec<_> = step(
        &mut state,
        PanelEvent::Open {
            configure_serial: 1,
            passive: false,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(eff, vec![PanelEffect::EmitConfigured { serial: 1 }]);
    assert!(state.is_opening() && !state.is_passive());

    // Mismatched serial must NOT attach or show the panel.
    assert!(
        step(
            &mut state,
            PanelEvent::FrameCommitted {
                configure_serial: 99
            }
        )
        .is_empty()
    );
    assert!(state.is_opening());

    // Matching first frame commits -> Opening -> Open + AttachChildAndOrderFront.
    let eff: Vec<_> = step(
        &mut state,
        PanelEvent::FrameCommitted {
            configure_serial: 1,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(eff, vec![PanelEffect::AttachChildAndOrderFront]);
    assert!(state.is_open());

    // Reposition while Open emits Repositioned + Configured with new serial.
    let eff: Vec<_> = step(
        &mut state,
        PanelEvent::Reposition {
            token: 7,
            configure_serial: 2,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(
        eff,
        vec![PanelEffect::EmitRepositionedAndConfigured {
            token: 7,
            serial: 2
        }]
    );

    // Committing updated frame applies new panel frame.
    let eff: Vec<_> = step(
        &mut state,
        PanelEvent::FrameCommitted {
            configure_serial: 2,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(eff, vec![PanelEffect::ApplyPanelFrame]);

    // Scale update sanitizes and syncs backing scale.
    let eff: Vec<_> = step(&mut state, PanelEvent::ScaleChanged { scale_factor: 2.0 })
        .into_iter()
        .collect();
    assert_eq!(eff, vec![PanelEffect::SyncBackingScale(2.0)]);

    // Teardown strictly enforces: DropGpuSurface -> DetachChildWindow -> OrderOutAndClosePanel.
    let mut teardown_log = Vec::new();
    teardown_log.extend(step(&mut state, PanelEvent::BeginClose));
    assert_eq!(
        state,
        PanelLifecycle::Closing {
            stage: CloseStage::DroppingSurface { detach_child: true }
        }
    );
    // Out-of-order completion events before SurfaceDropped are ignored!
    assert!(step(&mut state, PanelEvent::ChildDetached).is_empty());
    assert!(step(&mut state, PanelEvent::PanelClosed).is_empty());
    assert!(step(&mut state, PanelEvent::BeginClose).is_empty());

    teardown_log.extend(step(&mut state, PanelEvent::SurfaceDropped));
    assert_eq!(
        state,
        PanelLifecycle::Closing {
            stage: CloseStage::DetachingChild
        }
    );
    assert!(step(&mut state, PanelEvent::PanelClosed).is_empty());

    teardown_log.extend(step(&mut state, PanelEvent::ChildDetached));
    assert_eq!(
        state,
        PanelLifecycle::Closing {
            stage: CloseStage::ClosingPanel
        }
    );

    teardown_log.extend(step(&mut state, PanelEvent::PanelClosed));
    assert!(state.is_closed());

    assert_eq!(
        teardown_log,
        vec![
            PanelEffect::DropGpuSurface,
            PanelEffect::DetachChildWindow,
            PanelEffect::OrderOutAndClosePanel,
        ]
    );
}

#[test]
fn lifecycle_close_during_opening_drops_surface_before_closing_and_skips_detach() {
    let mut state = PanelLifecycle::Closed;
    let _ = step(
        &mut state,
        PanelEvent::Open {
            configure_serial: 1,
            passive: true,
        },
    );
    assert!(state.is_passive());

    let mut log = Vec::new();
    log.extend(step(&mut state, PanelEvent::BeginClose));
    log.extend(step(&mut state, PanelEvent::SurfaceDropped));
    log.extend(step(&mut state, PanelEvent::PanelClosed));
    assert!(state.is_closed());

    assert_eq!(
        log,
        vec![
            PanelEffect::DropGpuSurface,
            PanelEffect::OrderOutAndClosePanel,
        ]
    );

    // Idempotent BeginClose on Closed is a no-op.
    assert!(step(&mut state, PanelEvent::BeginClose).is_empty());
}
