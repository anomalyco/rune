//! Headless `--chrome` macOS traffic-light overlay painting and 4 pt clearance checks.

use crate::runtime::RuntimeCore;
use crate::tooling::r2;

/// The 4 pt clearance box `[left, top, right, bottom]` around all three traffic lights,
/// whether Close sits on the left (LTR) or the right (RTL).
fn traffic_light_zone(lights: &[[f32; 4]; 3]) -> [f32; 4] {
    let m = 4.0;
    let left = lights.iter().map(|r| r[0]).fold(f32::INFINITY, f32::min);
    let top = lights.iter().map(|r| r[1]).fold(f32::INFINITY, f32::min);
    let right = lights.iter().map(|r| r[0] + r[2]).fold(f32::NEG_INFINITY, f32::max);
    let bottom = lights.iter().map(|r| r[1] + r[3]).fold(f32::NEG_INFINITY, f32::max);
    [left - m, top - m, right + m, bottom + m]
}

fn paint_traffic_lights_with(
    w: u32,
    h: u32,
    scale: f32,
    lights: &[[f32; 4]; 3],
    mut blend: impl FnMut(u32, u32, [f32; 3], f32),
) {
    const COLORS: [[f32; 3]; 3] = [[255.0, 95.0, 87.0], [254.0, 188.0, 46.0], [40.0, 200.0, 64.0]];
    let mut put = |x: i64, y: i64, c: [f32; 3], a: f32| {
        if x < 0 || y < 0 || x >= i64::from(w) || y >= i64::from(h) || a <= 0.0 {
            return;
        }
        blend(x as u32, y as u32, c, a);
    };
    for (r, c) in lights.iter().zip(COLORS) {
        let (cx, cy, rad) = ((r[0] + r[2] / 2.0) * scale, (r[1] + r[3] / 2.0) * scale, r[2] / 2.0 * scale);
        for y in (cy - rad - 1.0) as i64..=(cy + rad + 1.0) as i64 {
            let dy = y as f32 + 0.5 - cy;
            let dy2 = dy * dy;
            for x in (cx - rad - 1.0) as i64..=(cx + rad + 1.0) as i64 {
                let dx = x as f32 + 0.5 - cx;
                let d = (dx * dx + dy2).sqrt();
                put(x, y, c, (rad - d + 0.5).clamp(0.0, 1.0));
            }
        }
    }
    let zone = traffic_light_zone(lights);
    let (x0, y0) = (zone[0] * scale, zone[1] * scale);
    let (x1, y1) = (zone[2] * scale, zone[3] * scale);
    let cyan = [0.0, 200.0, 255.0];
    for x in x0 as i64..=x1 as i64 {
        put(x, y0 as i64, cyan, 0.8);
        put(x, y1 as i64, cyan, 0.8);
    }
    for y in y0 as i64..=y1 as i64 {
        put(x0 as i64, y, cyan, 0.8);
        put(x1 as i64, y, cyan, 0.8);
    }
}

/// Antialiased discs where macOS draws close, minimise and zoom, plus a hairline box 4 pt
/// around them (the clearance an app should keep).
#[doc(hidden)] pub fn paint_traffic_lights(px: &mut [u8], w: u32, h: u32, scale: f32, lights: &[[f32; 4]; 3]) {
    paint_traffic_lights_with(w, h, scale, lights, |x, y, c, a| {
        let i = ((y * w + x) * 4) as usize;
        for k in 0..3 {
            px[i + k] = (f32::from(px[i + k]) * (1.0 - a) + c[k] * a).round() as u8;
        }
    });
}

/// Same as [`paint_traffic_lights`] for tightly packed 16-bit LE `rgba64le` buffers.
#[doc(hidden)] pub fn paint_traffic_lights_rgba64le(px: &mut [u8], w: u32, h: u32, scale: f32, lights: &[[f32; 4]; 3]) {
    paint_traffic_lights_with(w, h, scale, lights, |x, y, c, a| {
        let i = ((y * w + x) * 8) as usize;
        for k in 0..3 {
            let off = i + k * 2;
            let cur = f32::from(u16::from_le_bytes([px[off], px[off + 1]]));
            let next = (cur * (1.0 - a) + c[k] * 257.0 * a).round().clamp(0.0, 65_535.0) as u16;
            let [lo, hi] = next.to_le_bytes();
            px[off] = lo;
            px[off + 1] = hi;
        }
    });
}

/// Visible text, icons and controls whose drawn rect comes within 4 pt of a traffic light.
#[doc(hidden)] pub fn traffic_light_overlaps(rt: &RuntimeCore, lights: &[[f32; 4]; 3]) -> Vec<(String, [f32; 4])> {
    let zone = traffic_light_zone(lights);
    rt.elements().into_iter().filter_map(|e| {
        let drawn = e.text.is_some() || matches!(e.role, "icon" | "button" | "textbox");
        let v = e.visible;
        let (x1, y1) = (v[0] + v[2], v[1] + v[3]);
        (drawn && e.opacity > 0.01 && v[2] > 0.0 && v[3] > 0.0
            && v[0] < zone[2] && x1 > zone[0] && v[1] < zone[3] && y1 > zone[1])
            .then_some((e.path, e.visible))
    }).collect()
}

/// Lists visible text, icons and controls whose drawn rect comes within 4 pt of a traffic light.
#[doc(hidden)] pub fn report_traffic_light_overlaps(rt: &RuntimeCore, lights: &[[f32; 4]; 3]) {
    let overlaps = traffic_light_overlaps(rt, lights);
    for (path, visible) in &overlaps {
        eprintln!("rune: chrome: {path} overlaps the traffic lights at {:?}", visible.map(r2));
    }
    eprintln!("rune: chrome: traffic lights at {:?}, {} overlapping elements", lights[0].map(r2), overlaps.len());
}
