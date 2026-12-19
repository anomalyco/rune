//! Regression guards for #9792:
//! - UI shell and headless/tooling features (`desktop-shell`, `web-browser`, `headless`, `tooling`)
//!   imply `uber-shaders` in `crates/rune/Cargo.toml`, while lean `full-runtime` and `flat-core`
//!   keep `uber-shaders` opt-in. Checked directly against the manifest because `rune`'s own
//!   `[dev-dependencies]` always enable `rune-render-core/test-hooks` during `cargo test -p rune`.
//! - A filled [`rune::Shape`] triangle inside [`rune::canvas`] renders non-background pixels
//!   matching its fill color alongside a solid rectangle when stepped through the public
//!   headless stepper without calling any `test-hooks`-gated APIs.

fn feature_entries(manifest: &str, name: &str) -> Vec<String> {
    let features = manifest
        .split("[features]\n")
        .nth(1)
        .expect("crates/rune/Cargo.toml must define [features]")
        .split("\n[")
        .next()
        .unwrap_or("");
    let prefix = format!("{name} = [");
    let start = features
        .lines()
        .position(|line| line.trim_start().starts_with(&prefix))
        .unwrap_or_else(|| panic!("missing feature `{name}` in crates/rune/Cargo.toml"));
    let mut joined = String::new();
    for line in features.lines().skip(start) {
        let code = line.split('#').next().unwrap_or(line).trim();
        joined.push_str(code);
        if code.ends_with(']') {
            break;
        }
    }
    let inner = joined
        .strip_prefix(&prefix)
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or_else(|| panic!("unterminated feature `{name}`: {joined}"));
    inner
        .split(',')
        .map(|entry| entry.trim().trim_matches('"').to_string())
        .filter(|entry| !entry.is_empty())
        .collect()
}

#[test]
fn ui_shell_features_imply_uber_shaders_while_lean_runtimes_stay_opt_in() {
    let manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
        .expect("read crates/rune/Cargo.toml")
        .replace("\r\n", "\n");

    let uber = feature_entries(&manifest, "uber-shaders");
    for required in [
        "full-runtime",
        "rune-gpu/uber-shaders",
        "rune-render-core/uber-shaders",
    ] {
        assert!(
            uber.iter().any(|entry| entry == required),
            "uber-shaders must enable `{required}`, got {uber:?}"
        );
    }

    for feat in ["desktop-shell", "web-browser", "headless", "tooling"] {
        let entries = feature_entries(&manifest, feat);
        assert!(
            entries.iter().any(|entry| entry == "uber-shaders"),
            "feature `{feat}` must imply `uber-shaders`, got {entries:?}"
        );
    }

    for lean in ["full-runtime", "flat-core"] {
        let entries = feature_entries(&manifest, lean);
        assert!(
            !entries.iter().any(|entry| entry == "uber-shaders"),
            "lean feature `{lean}` must not imply `uber-shaders`, got {entries:?}"
        );
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn filled_canvas_triangle_renders_non_background_pixels_alongside_rect() {
    use std::sync::Arc;

    use rune::render::Gpu;
    use rune::tooling::HeadlessStepperConfig;
    use rune::{App, AppSpec, Color, Cx, El, Shape, canvas, row};

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let fill = Color::srgb(0xef5138);
        let shape = Shape::new().fill([[5.0, 25.0], [15.0, 3.0], [25.0, 25.0]], fill);
        row()
            .w_full()
            .h_full()
            .fill(Color::WHITE)
            .child(canvas(shape).size(30.0, 30.0))
            .child(row().size(30.0, 30.0).fill(fill))
    }

    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    let spec = AppSpec::new("canvas-triangle", (200.0, 100.0), || (), view);
    let mut stepper = App::new(spec)
        .headless_stepper_with_gpu(Arc::new(gpu), HeadlessStepperConfig::default().scale(1.5))
        .expect("create headless stepper");
    let (frame, timings) = stepper.step_and_read_rgba().expect("step and read frame");
    assert_eq!(frame.size(), (300, 150));
    assert!(timings.instance_count > 0);

    let bg = frame.pixel(110, 22).expect("background pixel");
    let tri = frame.pixel(22, 22).expect("triangle interior pixel");
    let rect = frame.pixel(67, 22).expect("rectangle interior pixel");
    assert_eq!(
        bg,
        [255, 255, 255, 255],
        "expected white background, got {bg:?}"
    );
    assert_ne!(
        tri, bg,
        "filled canvas triangle must render non-background pixels"
    );
    for (label, got) in [("triangle", tri), ("rectangle", rect)] {
        for (ch, (g, w)) in got.into_iter().zip([239u8, 81, 56, 255]).enumerate() {
            assert!(
                (i32::from(g) - i32::from(w)).abs() <= 2,
                "{label} channel {ch}: got {g}, want ~{w} (pixel {got:?})"
            );
        }
    }
    stepper.finish().expect("finish headless stepper");
}
