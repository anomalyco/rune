//! Deterministic unit and headless integration tests for `--plan FILE.json|-` (`#4484`).

use std::path::{Path, PathBuf};

use super::parse::{
    BaselineDefaults, PlanCrop, ShotSizing, normalize_out_path, parse_plan_json, resolve_shots,
};
use crate::tooling::{Args, PreferPrefs};

fn default_base() -> BaselineDefaults {
    BaselineDefaults {
        size: (960.0, 240.0),
        stage: None,
        scale: 2.0,
        dark: true,
        reduce_motion: false,
        reduce_transparency: false,
        increase_contrast: false,
        text_scale: 1.0,
        at: 0.0,
        fps: 60.0,
        whole_window: false,
        settle: false,
        time_scale: 1.0,
    }
}

#[test]
fn parse_plan_accepts_full_schema_and_sorts_paired_at_arrays() {
    let json = r#"[
        {
            "story": "Motion/Slide",
            "variant": "Big",
            "theme": "light",
            "stage": "840x900",
            "scale": 1.5,
            "prefer": "reduce-motion, increase-contrast",
            "text_scale": 1.25,
            "at": 0.5,
            "fps": 30,
            "crop": "puck",
            "whole_window": false,
            "settle": true,
            "out": "gallery/slide-big-light.png"
        },
        {
            "story": "Cards/Hero",
            "variant": 2,
            "theme": "dark",
            "size": [1200, 720],
            "prefer": ["reduce-transparency"],
            "text_scale": 10.0,
            "crop": [10, 20, 100, 50],
            "out": "hero.png"
        },
        {
            "story": "Motion/Pulse",
            "variant": null,
            "theme": null,
            "stage": [400, 300],
            "prefer": { "reduce_motion": false, "increase_contrast": true },
            "crop": "4, 8, 32, 16",
            "at": [0.6, 0.0, 0.3],
            "out": ["p2.png", "p0.png", "p1.png"]
        }
    ]"#;
    let raw = parse_plan_json(json).unwrap();
    assert_eq!(raw.len(), 5);

    assert_eq!(raw[0].index, 0);
    assert_eq!(raw[0].story, "Motion/Slide");
    assert_eq!(raw[0].variant.as_deref(), Some("Big"));
    assert_eq!(raw[0].dark, Some(false));
    assert_eq!(raw[0].sizing, ShotSizing::Stage((840.0, 900.0)));
    assert_eq!(raw[0].scale, Some(1.5));
    assert_eq!(
        raw[0].prefer,
        PreferPrefs { reduce_motion: Some(true), reduce_transparency: None, increase_contrast: Some(true) }
    );
    assert_eq!(raw[0].text_scale, Some(1.25));
    assert_eq!(raw[0].at, Some(0.5));
    assert_eq!(raw[0].fps, Some(30.0));
    assert_eq!(raw[0].crop, Some(PlanCrop::Key("puck".into())));
    assert_eq!(raw[0].whole_window, Some(false));
    assert_eq!(raw[0].settle, Some(true));
    assert_eq!(raw[0].out, PathBuf::from("gallery/slide-big-light.png"));

    assert_eq!(raw[1].index, 1);
    assert_eq!(raw[1].variant.as_deref(), Some("2"));
    assert_eq!(raw[1].dark, Some(true));
    assert_eq!(raw[1].sizing, ShotSizing::Window((1200.0, 720.0)));
    assert_eq!(
        raw[1].prefer,
        PreferPrefs { reduce_motion: None, reduce_transparency: Some(true), increase_contrast: None }
    );
    assert_eq!(raw[1].text_scale, Some(5.0), "text_scale clamps via host sanitizer to 0.25..=5.0");
    assert_eq!(raw[1].crop, Some(PlanCrop::Rect([10.0, 20.0, 100.0, 50.0])));

    // Paired `at`/`out` arrays expand stably sorted by `at` while preserving their shot index.
    assert_eq!((raw[2].index, raw[2].at, raw[2].out.as_path()), (2, Some(0.0), Path::new("p0.png")));
    assert_eq!((raw[3].index, raw[3].at, raw[3].out.as_path()), (2, Some(0.3), Path::new("p1.png")));
    assert_eq!((raw[4].index, raw[4].at, raw[4].out.as_path()), (2, Some(0.6), Path::new("p2.png")));
    assert_eq!(raw[2].sizing, ShotSizing::Stage((400.0, 300.0)));
    assert_eq!(raw[2].crop, Some(PlanCrop::Rect([4.0, 8.0, 32.0, 16.0])));
    assert_eq!(
        raw[2].prefer,
        PreferPrefs { reduce_motion: Some(false), reduce_transparency: None, increase_contrast: Some(true) }
    );
}

#[test]
fn resolve_shots_inherits_cli_defaults_and_isolates_overrides() {
    let raw = parse_plan_json(r#"[
        { "story": "A", "out": "a.png", "prefer": { "reduce_motion": false }, "text_scale": 0.5, "size": "640x480" },
        { "story": "B", "out": "b.png" }
    ]"#).unwrap();
    let mut args = Args::defaults();
    args.crop_key = Some("badge".into());
    let base = BaselineDefaults {
        stage: Some((800.0, 600.0)),
        scale: 3.0,
        dark: false,
        reduce_motion: true,
        reduce_transparency: true,
        increase_contrast: false,
        text_scale: 1.4,
        at: 0.25,
        fps: 40.0,
        whole_window: true,
        settle: true,
        ..default_base()
    };
    let shots = resolve_shots(raw, &args, base).unwrap();
    assert_eq!(shots.len(), 2);

    // Shot 0 overrides reduce_motion to false, text_scale to 0.5, and sizing to explicit Window.
    assert!(!shots[0].reduce_motion);
    assert!(shots[0].reduce_transparency);
    assert!(!shots[0].increase_contrast);
    assert_eq!(shots[0].text_scale, 0.5);
    assert_eq!(shots[0].sizing, ShotSizing::Window((640.0, 480.0)));
    assert_eq!(shots[0].target_frame, 10);
    assert_eq!(shots[0].crop, Some(PlanCrop::Key("badge".into())));
    assert!(shots[0].whole_window);
    assert!(shots[0].settle);

    // Shot 1 falls back cleanly to baseline defaults (no leakage from shot 0).
    assert!(shots[1].reduce_motion);
    assert!(shots[1].reduce_transparency);
    assert!(!shots[1].dark);
    assert_eq!(shots[1].text_scale, 1.4);
    assert_eq!(shots[1].scale, 3.0);
    assert_eq!(shots[1].sizing, ShotSizing::Default);
}

#[test]
fn parse_plan_rejects_invalid_inputs_with_clear_errors() {
    let cases: &[(&str, &str)] = &[
        ("", "invalid --plan JSON"),
        ("{not json", "invalid --plan JSON"),
        ("{}", "non-empty array"),
        ("123", "non-empty array"),
        ("[]", "at least one shot"),
        ("[42]", "shot #0"),
        (r#"[{"story":"A","out":"a.png","theem":"dark"}]"#, "unknown field"),
        (r#"[{"out":"a.png"}]"#, "\"story\""),
        (r#"[{"story":"","out":"a.png"}]"#, "\"story\""),
        (r#"[{"story":"   ","out":"a.png"}]"#, "\"story\""),
        (r#"[{"story":1,"out":"a.png"}]"#, "\"story\""),
        (r#"[{"story":"A"}]"#, "\"out\""),
        (r#"[{"story":"A","out":""}]"#, "\"out\""),
        (r#"[{"story":"A","out":"  "}]"#, "\"out\""),
        (r#"[{"story":"A","out":"a\u0000b.png"}]"#, "\"out\""),
        (r#"[{"story":"A","out":7}]"#, "\"out\""),
        (r#"[{"story":"A","out":"a.png","variant":""}]"#, "\"variant\""),
        (r#"[{"story":"A","out":"a.png","variant":"  "}]"#, "\"variant\""),
        (r#"[{"story":"A","out":"a.png","variant":0}]"#, "\"variant\""),
        (r#"[{"story":"A","out":"a.png","variant":-2}]"#, "\"variant\""),
        (r#"[{"story":"A","out":"a.png","variant":1.5}]"#, "\"variant\""),
        (r#"[{"story":"A","out":"a.png","variant":true}]"#, "\"variant\""),
        (r#"[{"story":"A","out":"a.png","size":"800x600","stage":"400x300"}]"#, "conflicts"),
        (r#"[{"story":"A","out":"a.png","size":"0x600"}]"#, "shot #0"),
        (r#"[{"story":"A","out":"a.png","size":"bad"}]"#, "shot #0"),
        (r#"[{"story":"A","out":"a.png","size":[800]}]"#, "\"size\""),
        (r#"[{"story":"A","out":"a.png","size":[800,-1]}]"#, "\"size\""),
        (r#"[{"story":"A","out":"a.png","stage":[0,100]}]"#, "\"stage\""),
        (r#"[{"story":"A","out":"a.png","stage":[1e40,100]}]"#, "\"stage\""),
        (r#"[{"story":"A","out":"a.png","theme":"sepia"}]"#, "\"theme\""),
        (r#"[{"story":"A","out":"a.png","theme":""}]"#, "\"theme\""),
        (r#"[{"story":"A","out":"a.png","theme":true}]"#, "\"theme\""),
        (r#"[{"story":"A","out":"a.png","prefer":""}]"#, "shot #0"),
        (r#"[{"story":"A","out":"a.png","prefer":"unknown"}]"#, "shot #0"),
        (r#"[{"story":"A","out":"a.png","prefer":["reduce-motion,increase-contrast"]}]"#, "\"prefer\""),
        (r#"[{"story":"A","out":"a.png","prefer":{"bad":true}}]"#, "shot #0"),
        (r#"[{"story":"A","out":"a.png","prefer":{"reduce_motion":"yes"}}]"#, "shot #0"),
        (r#"[{"story":"A","out":"a.png","prefer":123}]"#, "\"prefer\""),
        (r#"[{"story":"A","out":"a.png","text_scale":0}]"#, "shot #0"),
        (r#"[{"story":"A","out":"a.png","text_scale":-1.2}]"#, "shot #0"),
        (r#"[{"story":"A","out":"a.png","text_scale":1e40}]"#, "shot #0"),
        (r#"[{"story":"A","out":"a.png","text_scale":"1.2"}]"#, "shot #0"),
        (r#"[{"story":"A","out":"a.png","at":-0.1}]"#, "\"at\""),
        (r#"[{"story":"A","out":"a.png","at":999999}]"#, "\"at\""),
        (r#"[{"story":"A","out":"a.png","at":"0.5"}]"#, "\"at\""),
        (r#"[{"story":"A","out":[],"at":[]}]"#, "must not be empty"),
        (r#"[{"story":"A","out":["a.png"],"at":[0.0,0.5]}]"#, "must match"),
        (r#"[{"story":"A","out":"a.png","at":[0.0,0.5]}]"#, "must be an array"),
        (r#"[{"story":"A","out":["a.png","b.png"],"at":0.5}]"#, "matching \"at\" array"),
        (r#"[{"story":"A","out":"a.png","crop":""}]"#, "\"crop\""),
        (r#"[{"story":"A","out":"a.png","crop":"1,2,3"}]"#, "\"crop\""),
        (r#"[{"story":"A","out":"a.png","crop":"0,0,0,10"}]"#, "\"crop\""),
        (r#"[{"story":"A","out":"a.png","crop":"-1,0,10,10"}]"#, "\"crop\""),
        (r#"[{"story":"A","out":"a.png","crop":[0,0,10,-5]}]"#, "\"crop\""),
        (r#"[{"story":"A","out":"a.png","crop":[1,2]}]"#, "\"crop\""),
        (r#"[{"story":"A","out":"a.png","scale":0}]"#, "\"scale\""),
        (r#"[{"story":"A","out":"a.png","scale":-2}]"#, "\"scale\""),
        (r#"[{"story":"A","out":"a.png","scale":1e40}]"#, "\"scale\""),
        (r#"[{"story":"A","out":"a.png","whole_window":"yes"}]"#, "\"whole_window\""),
        (r#"[{"story":"A","out":"a.png","settle":1}]"#, "\"settle\""),
        (r#"[{"story":"A","out":"a.png","fps":0}]"#, "\"fps\""),
        (r#"[{"story":"A","out":"a.png","fps":50000}]"#, "\"fps\""),
    ];
    for &(input, needle) in cases {
        let err = parse_plan_json(input).expect_err(&format!("expected error for {input}"));
        assert!(err.contains(needle), "input={input} err={err:?} missing {needle:?}");
    }

    // Frame count cap catches huge `at * fps` combinations before stepping.
    let huge = parse_plan_json(r#"[{"story":"A","out":"a.png","at":10000,"fps":1000}]"#).unwrap();
    let err = resolve_shots(huge, &Args::defaults(), default_base()).unwrap_err();
    assert!(err.contains("frame limit"), "unexpected err: {err}");
}

#[test]
fn normalize_out_path_adds_dot_for_bare_filename() {
    assert_eq!(normalize_out_path(Path::new("shot.png")), PathBuf::from("./shot.png"));
    assert_eq!(normalize_out_path(Path::new("dir/shot.png")), PathBuf::from("dir/shot.png"));
}

#[cfg(not(target_arch = "wasm32"))]
mod integration {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::tooling::{Args, headless, headless_run};
    use crate::{App, AppSpec, Color, Compositor, Cx, El, Frame, Playground, Stage, Story, el, oklch};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(label: &str) -> Self {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("rune-plan-{label}-{}-{n}", std::process::id()));
            std::fs::remove_dir_all(&path).ok();
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn path(&self) -> &Path { &self.0 }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    #[derive(Default)]
    struct GalleryState {
        x: f32,
        box_size: f32,
    }

    #[derive(Default)]
    struct OwnCounter {
        ticks: u32,
        big: bool,
    }

    fn gallery_view(s: &GalleryState, cx: &mut Cx<GalleryState>) -> El {
        let bg = if cx.system_dark() {
            Color { r: 0.1, g: 0.12, b: 0.18, a: 1.0 }
        } else {
            Color { r: 0.94, g: 0.95, b: 0.98, a: 1.0 }
        };
        let puck_color = if cx.system_reduced_motion() {
            oklch(0.72, 0.18, 250.0)
        } else if cx.system_increased_contrast() {
            Color { r: 1.0, g: 1.0, b: 0.0, a: 1.0 }
        } else {
            oklch(0.65, 0.2, 30.0)
        };
        let scaled = s.box_size * cx.system_text_scale();
        el().key("gallery-stage-root")
            .w_full()
            .h_full()
            .fill(bg)
            .child(
                el().key("puck")
                    .absolute(s.x, 12.0)
                    .size(scaled, scaled)
                    .fill(puck_color),
            )
    }

    #[allow(clippy::type_complexity)]
    static SCENES: &[(&str, fn(&mut GalleryState))] = &[
        ("Motion/Slide", |s| s.box_size = 20.0),
        ("Static/Card", |s| { s.x = 8.0; s.box_size = 30.0; }),
    ];

    fn make_app(init_count: Arc<AtomicUsize>, own_inits: Arc<AtomicUsize>) -> App<GalleryState> {
        let own_inits_cb = Arc::clone(&own_inits);
        let own_story = Story::new(
            "Own/Counter",
            move || {
                own_inits_cb.fetch_add(1, Ordering::Relaxed);
                OwnCounter::default()
            },
            |p: &OwnCounter, cx: &mut Cx<OwnCounter>| {
                let sz = if p.big { 44.0 } else { 22.0 };
                let fill = if p.ticks > 0 {
                    Color { r: 0.1, g: 0.85, b: 0.3, a: 1.0 }
                } else if cx.system_dark() {
                    Color { r: 0.2, g: 0.2, b: 0.6, a: 1.0 }
                } else {
                    Color { r: 0.85, g: 0.85, b: 0.95, a: 1.0 }
                };
                el().key("own-root")
                    .w_full()
                    .h_full()
                    .fill(fill)
                    .child(el().key("own-dot").size(sz, sz).fill(Color { r: 0.9, g: 0.2, b: 0.2, a: 1.0 }))
            },
        )
        .stage(Stage::Fill)
        .variant("Compact", |p| p.big = false)
        .variant("Large", |p| p.big = true)
        .trigger('r', "Tick", |_, play| play.after(0.2, |p, _| p.ticks += 1));

        let pg = Playground::<GalleryState>::new()
            .enabled(true)
            .stage("Slide", Stage::Fill)
            .stage("Card", Stage::Fill)
            .widths(|| (220.0, 280.0), |_, _| {})
            .trigger("Slide", 'r', "Move", |_, play| play.after(0.25, |s, _| s.x = 64.0))
            .variant("Slide", "Small", |s| s.box_size = 20.0)
            .variant("Slide", "Big", |s| s.box_size = 40.0)
            .story(own_story);

        let mut spec = AppSpec::new("plan-test", (960.0, 240.0), GalleryState::default, gallery_view);
        spec.scenes = SCENES;
        App::new(spec)
            .init(move || {
                init_count.fetch_add(1, Ordering::Relaxed);
                GalleryState::default()
            })
            .playground(pg)
    }

    fn png_size(path: &Path) -> (u32, u32) {
        let b = std::fs::read(path).unwrap();
        let be = |i: usize| u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        (be(16), be(20))
    }

    #[test]
    fn plan_rejects_missing_file_disabled_playground_and_bad_story_before_writing() {
        let dir = TempDir::new("validate");

        // Missing file returns an error without panicking.
        let missing = dir.path().join("nope.json");
        let err = make_app(Default::default(), Default::default())
            .args(["--plan".into(), missing.to_string_lossy().into_owned()])
            .try_run()
            .unwrap_err();
        assert!(err.contains("nope.json"), "unexpected err: {err}");

        // Valid plan on an app without an enabled playground fails cleanly before GPU setup.
        let ok_plan = dir.path().join("ok.json");
        let out0 = dir.path().join("out0.png");
        std::fs::write(
            &ok_plan,
            rune_json::json!([{ "story": "Motion/Slide", "out": out0.to_string_lossy() }]).to_string(),
        ).unwrap();
        let no_pg_spec = AppSpec::new("nopg", (320.0, 200.0), GalleryState::default, gallery_view);
        let err = App::new(no_pg_spec)
            .args(["--plan".into(), ok_plan.to_string_lossy().into_owned()])
            .try_run()
            .unwrap_err();
        assert!(err.contains("App::playground"), "unexpected err: {err}");
        assert!(!out0.exists());

        // Unknown story on shot #1 fails up front and writes zero PNGs (not even shot #0).
        let bad_story = dir.path().join("bad-story.json");
        let out1 = dir.path().join("out1.png");
        std::fs::write(
            &bad_story,
            rune_json::json!([
                { "story": "Motion/Slide", "out": out0.to_string_lossy() },
                { "story": "Does/NotExist", "out": out1.to_string_lossy() }
            ]).to_string(),
        ).unwrap();
        let err = make_app(Default::default(), Default::default())
            .args(["--plan".into(), bad_story.to_string_lossy().into_owned()])
            .try_run()
            .unwrap_err();
        assert!(err.contains("shot #1") && err.contains("no story"), "unexpected err: {err}");
        assert!(!out0.exists() && !out1.exists());

        // Unknown variant on shot #1 also fails up front.
        let bad_var = dir.path().join("bad-var.json");
        std::fs::write(
            &bad_var,
            rune_json::json!([
                { "story": "Motion/Slide", "variant": "Big", "out": out0.to_string_lossy() },
                { "story": "Motion/Slide", "variant": "Giant", "out": out1.to_string_lossy() }
            ]).to_string(),
        ).unwrap();
        let err = make_app(Default::default(), Default::default())
            .args(["--plan".into(), bad_var.to_string_lossy().into_owned()])
            .try_run()
            .unwrap_err();
        assert!(err.contains("shot #1") && err.contains("no variant"), "unexpected err: {err}");
        assert!(!out0.exists());
    }

    #[test]
    fn plan_runs_multi_story_gallery_in_one_app_with_stage_theme_prefs_and_multi_at() {
        if !crate::render::Gpu::test_adapter_available() { return; }
        let _turn = headless_run::test_turn();
        let dir = TempDir::new("gallery");

        let p_slide_t0 = dir.path().join("nested/slide_t0.png");
        let p_slide_t1 = dir.path().join("nested/slide_t1.png");
        let p_slide_back = dir.path().join("slide_back.png");
        let p_slide_light = dir.path().join("slide_light.png");
        let p_slide_big_puck = dir.path().join("slide_big_puck.png");
        let p_slide_default_puck = dir.path().join("slide_default_puck.png");
        let p_slide_rm = dir.path().join("slide_rm.png");
        let p_slide_reset = dir.path().join("slide_reset.png");
        let p_slide_rect = dir.path().join("slide_rect.png");
        let p_slide_whole = dir.path().join("slide_whole.png");
        let p_own_t0 = dir.path().join("own_t0.png");
        let p_own_t1 = dir.path().join("own_t1.png");
        let p_own_fresh = dir.path().join("own_fresh.png");

        let plan_path = dir.path().join("plan.json");
        let plan = rune_json::json!([
            // Multi-at array (intentionally unsorted -> sorted to [0.0, 0.4] on one stage).
            {
                "story": "Motion/Slide",
                "stage": "320x200",
                "scale": 2,
                "fps": 20,
                "theme": "dark",
                "at": [0.4, 0.0],
                "out": [p_slide_t1.to_string_lossy(), p_slide_t0.to_string_lossy()]
            },
            // Rewinding `at` to 0.0 resets the stage fresh.
            {
                "story": "Motion/Slide",
                "stage": "320x200",
                "scale": 2,
                "fps": 20,
                "theme": "dark",
                "at": 0.0,
                "out": p_slide_back.to_string_lossy()
            },
            // Light theme flip on same story.
            {
                "story": "Motion/Slide",
                "stage": "320x200",
                "scale": 2,
                "theme": "light",
                "out": p_slide_light.to_string_lossy()
            },
            // Variant "Big" (40 pt) with keyed crop + text_scale 1.5 -> 60 pt at 1x = 60x60 px.
            {
                "story": "Motion/Slide",
                "variant": "Big",
                "stage": [300, 180],
                "scale": 1,
                "text_scale": 1.5,
                "crop": "puck",
                "out": p_slide_big_puck.to_string_lossy()
            },
            // Omitting variant & text_scale resets back to variant 0 (20 pt) and text_scale 1.0 -> 40x40 px at 2x.
            {
                "story": "Motion/Slide",
                "stage": [300, 180],
                "scale": 2,
                "crop": "puck",
                "out": p_slide_default_puck.to_string_lossy()
            },
            // `prefer` override applies to this shot and does not leak to the next.
            {
                "story": "Static/Card",
                "stage": "240x160",
                "scale": 1,
                "prefer": "reduce-motion",
                "out": p_slide_rm.to_string_lossy()
            },
            {
                "story": "Static/Card",
                "stage": "240x160",
                "scale": 1,
                "out": p_slide_reset.to_string_lossy()
            },
            // Explicit rect crop relative to the stage (not the private sidebar widths).
            {
                "story": "Static/Card",
                "stage": "240x160",
                "scale": 1,
                "crop": [0, 0, 50, 40],
                "out": p_slide_rect.to_string_lossy()
            },
            // whole_window includes custom (220 + 280 + 2) pt columns around a 240 pt stage = 742x160 at 1x.
            {
                "story": "Static/Card",
                "stage": "240x160",
                "scale": 1,
                "whole_window": true,
                "out": p_slide_whole.to_string_lossy()
            },
            // Own-state Story: forward step reuses ONE init, rewinding re-inits fresh.
            {
                "story": "Own/Counter",
                "variant": 2,
                "stage": "200x120",
                "scale": 1,
                "fps": 20,
                "at": 0.0,
                "out": p_own_t0.to_string_lossy()
            },
            {
                "story": "Own/Counter",
                "variant": 2,
                "stage": "200x120",
                "scale": 1,
                "fps": 20,
                "at": 0.3,
                "out": p_own_t1.to_string_lossy()
            },
            {
                "story": "Own/Counter",
                "stage": "200x120",
                "scale": 1,
                "fps": 20,
                "at": 0.0,
                "out": p_own_fresh.to_string_lossy()
            }
        ]);
        std::fs::write(&plan_path, plan.to_string()).unwrap();

        let init_count = Arc::new(AtomicUsize::new(0));
        let own_inits = Arc::new(AtomicUsize::new(0));
        let report = make_app(Arc::clone(&init_count), Arc::clone(&own_inits))
            .args(["--plan".into(), plan_path.to_string_lossy().into_owned()])
            .try_run_report()
            .unwrap();
        assert!(report.is_some(), "--plan publishes a HeadlessRun report");
        assert_eq!(init_count.load(Ordering::Relaxed), 1, "app state initialized exactly once across all 13 shots");
        assert_eq!(own_inits.load(Ordering::Relaxed), 2, "forward step reused Own/Counter; reset created 2nd instance");

        // Stage sizing (custom 220/280 columns inverted cleanly).
        assert_eq!(png_size(&p_slide_t0), (640, 400));
        assert_eq!(png_size(&p_slide_t1), (640, 400));
        assert_eq!(png_size(&p_slide_big_puck), (60, 60));
        assert_eq!(png_size(&p_slide_default_puck), (40, 40));
        assert_eq!(png_size(&p_slide_rect), (50, 40));
        assert_eq!(png_size(&p_slide_whole), (742, 160));

        // Motion advanced between t=0.0 and t=0.4, and rewinding matches t=0.0 byte-for-byte.
        let b_t0 = std::fs::read(&p_slide_t0).unwrap();
        let b_t1 = std::fs::read(&p_slide_t1).unwrap();
        let b_back = std::fs::read(&p_slide_back).unwrap();
        assert_ne!(b_t0, b_t1, "moving story changed between at=0.0 and at=0.4");
        assert_eq!(b_t0, b_back, "rewinding at=0.0 matched fresh t=0.0 frame");

        // Compare directly against single-shot `--playground NAME --snap`.
        let single_t1 = dir.path().join("single_t1.png");
        headless(
            make_app(Default::default(), Default::default()),
            Args::parse_from([
                "--playground", "Motion/Slide", "--stage", "320x200", "--scale", "2",
                "--fps", "20", "--theme", "dark", "--at", "0.4",
                "--snap", single_t1.to_str().unwrap(),
            ].map(String::from).into()),
        );
        assert_eq!(b_t1, std::fs::read(&single_t1).unwrap(), "batch shot matches single --snap byte-for-byte");

        // Theme and prefer isolation.
        assert_ne!(b_t0, std::fs::read(&p_slide_light).unwrap(), "light theme differs from dark");
        assert_ne!(
            std::fs::read(&p_slide_rm).unwrap(),
            std::fs::read(&p_slide_reset).unwrap(),
            "reduce-motion shot differs and resets for following shot",
        );

        // Own-state story advanced and then reset cleanly.
        assert_ne!(std::fs::read(&p_own_t0).unwrap(), std::fs::read(&p_own_t1).unwrap());
        assert_ne!(std::fs::read(&p_own_t1).unwrap(), std::fs::read(&p_own_fresh).unwrap());
    }

    struct TintCompositor {
        calls: Arc<AtomicUsize>,
    }

    impl Compositor<GalleryState> for TintCompositor {
        fn render(&mut self, f: &mut Frame<'_, GalleryState>) {
            self.calls.fetch_add(1, Ordering::Relaxed);
            let clear = Color { r: 0.0, g: 0.8, b: 0.4, a: 1.0 };
            let _pass = f.encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                label: Some("tint-compositor-test"),
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: f.target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations {
                        load: rune_gpu::LoadOp::Clear(rune_gpu::Color {
                            r: f64::from(clear.r),
                            g: f64::from(clear.g),
                            b: f64::from(clear.b),
                            a: 1.0,
                        }),
                        store: rune_gpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
        }
    }

    #[test]
    fn plan_preserves_app_compositor_across_shots() {
        if !crate::render::Gpu::test_adapter_available() { return; }
        let _turn = headless_run::test_turn();
        let dir = TempDir::new("compositor");
        let calls = Arc::new(AtomicUsize::new(0));
        let out_a = dir.path().join("a.png");
        let out_b = dir.path().join("b.png");
        let plan_path = dir.path().join("plan.json");
        std::fs::write(
            &plan_path,
            rune_json::json!([
                { "story": "Motion/Slide", "stage": "120x80", "scale": 1, "out": out_a.to_string_lossy() },
                { "story": "Static/Card", "stage": "160x90", "scale": 1, "out": out_b.to_string_lossy() }
            ]).to_string(),
        ).unwrap();

        make_app(Default::default(), Default::default())
            .compositor(TintCompositor { calls: Arc::clone(&calls) })
            .args(["--plan".into(), plan_path.to_string_lossy().into_owned()])
            .try_run()
            .unwrap();

        assert_eq!(calls.load(Ordering::Relaxed), 2, "single compositor rendered both shots");
        let img_a = crate::tooling::test_png::open(&out_a).unwrap();
        let img_b = crate::tooling::test_png::open(&out_b).unwrap();
        assert_eq!(img_a.dimensions(), (120, 80));
        assert_eq!(img_b.dimensions(), (160, 90));
        let px = img_a.get_pixel(10, 10).0;
        assert!(px[1] > 180 && px[0] < 20, "compositor green clear reached stage-cropped PNG: {px:?}");
    }
}