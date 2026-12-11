use rune::{Color, Cx, Env, Runtime, col};

use super::*;
use crate::KeybindMetrics;

#[test]
fn pre_layout_measurement_matches_rendered_layout_including_text_scale() {
    for scale in [0.75f32, 1.0, 1.5, 2.0] {
        let k = Kit::neutral(true).with_text_scale(scale);
        let mut custom_k = Kit::neutral(true);
        custom_k.metrics.keybind = Some(KeybindMetrics {
            height: 20.0,
            padding_x: 7.0,
            radius: 4.0,
            border_width: 1.5,
            border_color: Color { r: 0.8, g: 0.3, b: 0.2, a: 1.0 },
            label: custom_k.ty.ui_medium,
            ..KeybindMetrics::kit(&custom_k)
        });
        let custom_k = custom_k.with_text_scale(scale);

        let empty: [&str; 0] = [];
        let specs: Vec<(&str, Keybind, &Kit)> = vec![
            ("empty", Keybind::new(&empty), &k),
            ("blank", Keybind::new(&[""]), &k),
            ("single-min", Keybind::new(&["k"]), &k),
            ("single-lower", Keybind::new(&["g"]).keep_case(), &k),
            ("single-wide-char", Keybind::new(&["W"]), &k),
            ("chord", Keybind::new(&["Ctrl", "Shift", "k"]), &k),
            ("words", Keybind::new(&["Space", "Page Up", "Esc"]), &k),
            ("ghost", Keybind::new(&["Cmd", "Enter"]).variant(KeybindVariant::Ghost), &k),
            ("custom-bordered", Keybind::new(&["Alt", "F12"]), &custom_k),
        ];

        let expected: Vec<(&str, [f32; 2])> = specs
            .iter()
            .map(|(name, kb, kit)| {
                let sz = kb.size(kit);
                assert_eq!(kb.measure_width(kit), sz[0], "scale={scale} {name}: measure_width == size[0]");
                (*name, sz)
            })
            .collect();

        let mut rt = Runtime::new(
            scale,
            move |&sc, _: &mut Cx<f32>| {
                let k = Kit::neutral(true).with_text_scale(sc);
                let mut custom_k = Kit::neutral(true);
                custom_k.metrics.keybind = Some(KeybindMetrics {
                    height: 20.0,
                    padding_x: 7.0,
                    radius: 4.0,
                    border_width: 1.5,
                    border_color: Color { r: 0.8, g: 0.3, b: 0.2, a: 1.0 },
                    label: custom_k.ty.ui_medium,
                    ..KeybindMetrics::kit(&custom_k)
                });
                let custom_k = custom_k.with_text_scale(sc);
                let empty: [&str; 0] = [];
                col()
                    .items_start()
                    .gap(4.0)
                    .child(Keybind::new(&empty).build(&k).key("empty"))
                    .child(Keybind::new(&[""]).build(&k).key("blank"))
                    .child(Keybind::new(&["k"]).build(&k).key("single-min"))
                    .child(Keybind::new(&["g"]).keep_case().build(&k).key("single-lower"))
                    .child(Keybind::new(&["W"]).build(&k).key("single-wide-char"))
                    .child(Keybind::new(&["Ctrl", "Shift", "k"]).build(&k).key("chord"))
                    .child(Keybind::new(&["Space", "Page Up", "Esc"]).build(&k).key("words"))
                    .child(Keybind::new(&["Cmd", "Enter"]).variant(KeybindVariant::Ghost).build(&k).key("ghost"))
                    .child(Keybind::new(&["Alt", "F12"]).build(&custom_k).key("custom-bordered"))
            },
            (1200.0, 600.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let els = rt.elements();
        for (name, exp) in expected {
            let el = els
                .iter()
                .find(|e| e.key.as_deref() == Some(name))
                .unwrap_or_else(|| panic!("missing {name} at scale {scale}"));
            assert!(
                (el.rect[2] - exp[0]).abs() <= 1.0,
                "scale={scale} {name}: width expected {}, rendered {}",
                exp[0],
                el.rect[2],
            );
            assert!(
                (el.rect[3] - exp[1]).abs() <= 0.5,
                "scale={scale} {name}: height expected {}, rendered {}",
                exp[1],
                el.rect[3],
            );
        }
    }

    // Scaled kit strictly increases measured width for word keycaps.
    let base = Keybind::new(&["Ctrl", "Space"]).measure_width(&Kit::neutral(true));
    let big = Keybind::new(&["Ctrl", "Space"]).measure_width(&Kit::neutral(true).with_text_scale(2.0));
    assert!(big > base * 1.4, "expected 2x text scale to widen keybind: base={base} big={big}");
}
