#[cfg(any(test, feature = "test-hooks", target_arch = "wasm32"))]
use rune_json::{Value, json};
pub use rune_el::web_image::{WebImageClip, WebImageDraw};
#[doc(hidden)] pub use rune_el::web_image::{css_fit, css_position};

/// Rounds `v` to 0.01 CSS pixels so bridge JSON stays compact and avoids float noise.
#[cfg(any(test, feature = "test-hooks", target_arch = "wasm32"))]
#[inline]
fn round2(v: f32) -> f64 {
    (f64::from(v) * 100.0).round() / 100.0
}

#[cfg(any(test, feature = "test-hooks", target_arch = "wasm32"))]
#[inline]
fn round4(v: f32) -> f64 {
    (f64::from(v) * 10_000.0).round() / 10_000.0
}


/// Serializes `draws` for `bridge.js::syncWebImages`.
#[cfg(any(test, feature = "test-hooks", target_arch = "wasm32"))]
#[doc(hidden)] pub fn to_json(draws: &[WebImageDraw]) -> String {
    if draws.is_empty() {
        return "[]".into();
    }
    let items: Vec<Value> = draws.iter().map(|d| {
        let mut obj: Vec<(String, Value)> = Vec::with_capacity(8);
        obj.push(("id".into(), Value::String(d.id.0.to_string())));
        obj.push(("u".into(), Value::String(d.url.to_string())));
        obj.push(("r".into(), json!(d.rect.map(round2))));
        if d.radii.iter().any(|&v| v > 0.05) {
            obj.push(("rad".into(), json!(d.radii.map(round2))));
        }
        if let Some(c) = d.clip {
            obj.push(("c".into(), json!(c.map(round2))));
        }
        if !d.rounded_clips.is_empty() {
            let clips: Vec<Value> = d.rounded_clips.iter().map(|rc| {
                json!([
                    round2(rc.rect[0]), round2(rc.rect[1]), round2(rc.rect[2]), round2(rc.rect[3]),
                    round2(rc.radii[0]), round2(rc.radii[1]), round2(rc.radii[2]), round2(rc.radii[3]),
                ])
            }).collect();
            obj.push(("rc".into(), Value::Array(clips)));
        }
        let fit = css_fit(d.fit, d.unscaled);
        if fit != "fill" {
            obj.push(("f".into(), Value::String(fit.into())));
        }
        let pos = css_position(d.anchor);
        if pos != "50% 50%" {
            obj.push(("p".into(), Value::String(pos.into())));
        }
        if d.nearest {
            obj.push(("n".into(), Value::Bool(true)));
        }
        if d.opacity < 0.999 {
            obj.push(("o".into(), json!((f64::from(d.opacity) * 1000.0).round() / 1000.0)));
        }
        if let Some(m) = d.transform {
            obj.push(("m".into(), json!([
                round4(m[0]), round4(m[1]), round4(m[2]), round4(m[3]), round2(m[4]), round2(m[5]),
            ])));
        }
        Value::Object(obj)
    }).collect();
    Value::Array(items).to_string()
}
