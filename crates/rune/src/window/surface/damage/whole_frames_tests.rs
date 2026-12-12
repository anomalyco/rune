//! Unit tests for `App::whole_frames`, `WindowSpec::whole_frames`, `WebIsland::whole_frames`,
//! `Damage::with_whole_frames`, and `RUNE_WHOLE_FRAMES` / `globalThis.RUNE_WHOLE_FRAMES` parsing.

use bytemuck::Zeroable;

use super::*;
use crate::render::{KIND_RECT, NO_CLIP};
use crate::{App, AppSpec, WebIsland, WindowSpec, el};

fn dummy_spec() -> AppSpec<()> {
    AppSpec::new("Test", (320.0, 200.0), || (), |_, _| el())
}

#[test]
fn whole_frames_string_parser_and_runtime_override_precedence() {
    for truthy in ["1", "true", "TRUE", "True", "on", "ON", "yes", "YES", " 1 ", " true "] {
        assert_eq!(
            parse_whole_frames_str(truthy),
            Some(true),
            "expected Some(true) for {truthy:?}"
        );
    }
    for falsy in ["0", "false", "FALSE", "False", "off", "OFF", "no", "NO", " 0 ", " off "] {
        assert_eq!(
            parse_whole_frames_str(falsy),
            Some(false),
            "expected Some(false) for {falsy:?}"
        );
    }
    for unset in ["", "   ", "maybe", "2", "auto"] {
        assert_eq!(
            parse_whole_frames_str(unset),
            None,
            "expected None for {unset:?}"
        );
    }

    let partial_default = Damage::with_whole_frames(false);
    let forced_whole = Damage::with_whole_frames(true);

    assert!(!partial_default.effective_whole_frames_with_override(None));
    assert!(partial_default.effective_whole_frames_with_override(Some(true)));
    assert!(!partial_default.effective_whole_frames_with_override(Some(false)));

    assert!(forced_whole.effective_whole_frames_with_override(None));
    assert!(forced_whole.effective_whole_frames_with_override(Some(true)));
    assert!(
        !forced_whole.effective_whole_frames_with_override(Some(false)),
        "explicit runtime override `false`/`0`/`off` must re-enable partial redraws"
    );
}

#[test]
fn app_window_spec_and_web_island_whole_frames_builders_and_inheritance() {
    let default_app = App::new(dummy_spec());
    assert!(!default_app.whole_frames, "App::whole_frames defaults to false");

    let whole_app = App::new(dummy_spec()).whole_frames(true);
    assert!(whole_app.whole_frames);
    let toggled_off = whole_app.whole_frames(false);
    assert!(!toggled_off.whole_frames);

    let spec = WindowSpec::new("aux", dummy_spec()).whole_frames(true);
    assert!(spec.app.whole_frames);

    // WebIsland inherits primary App::whole_frames when unset, and allows per-island overrides.
    let inherited = WebIsland::<()>::new("canvas-a", |_, _| el());
    assert_eq!(inherited.whole_frames, None);
    assert!(!inherited.effective_whole_frames(false));
    assert!(inherited.effective_whole_frames(true));

    let opt_out = WebIsland::<()>::new("canvas-b", |_, _| el()).whole_frames(false);
    assert_eq!(opt_out.whole_frames, Some(false));
    assert!(
        !opt_out.effective_whole_frames(true),
        "WebIsland::whole_frames(false) must override primary App::whole_frames(true)"
    );

    let opt_in = WebIsland::<()>::new("canvas-c", |_, _| el()).whole_frames(true);
    assert_eq!(opt_in.whole_frames, Some(true));
    assert!(
        opt_in.effective_whole_frames(false),
        "WebIsland::whole_frames(true) must override primary App::whole_frames(false)"
    );
}

#[test]
fn damage_with_whole_frames_forces_whole_plan_and_blocks_loop_patch() {
    if resolve_whole_frames_override().is_some() {
        return;
    }
    let size = (200, 80);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let atlas = GlyphAtlas::default();
    let fade = [0.0; 2];
    let frame_a = [Instance {
        rect: [10.0, 10.0, 20.0, 20.0],
        fill: [1.0, 0.0, 0.0, 1.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }];
    let frame_b = [Instance {
        rect: [40.0, 10.0, 20.0, 20.0],
        fill: [0.0, 1.0, 0.0, 1.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }];

    // Surface opted into `whole_frames(true)` always plans whole and rejects loop patching.
    let mut dmg = Damage::with_whole_frames(true);
    assert_eq!(
        dmg.plan(None, &frame_a, size, clear, 1, atlas, fade, true),
        Plan::All("whole frames")
    );
    assert_eq!(
        dmg.plan(Some(&frame_a), &frame_b, size, clear, 1, atlas, fade, true),
        Plan::All("whole frames")
    );
    assert_eq!(
        dmg.can_patch_loop(Some(&frame_b), &frame_b, &[0], size, clear, 1, atlas, fade),
        Err("whole frames")
    );

    // Turning `force_whole` off restores partial planning and loop patching.
    dmg.set_whole_frames(false);
    assert!(matches!(
        dmg.plan(Some(&frame_b), &frame_a, size, clear, 1, atlas, fade, true),
        Plan::Part { .. }
    ));
    assert_eq!(
        dmg.can_patch_loop(Some(&frame_a), &frame_a, &[0], size, clear, 1, atlas, fade),
        Ok(())
    );
}
