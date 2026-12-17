#![forbid(unsafe_code)]

//! Shared UI primitives and static metadata called ONLY by `settings` and `dashboard`.
//!
//! Because `lib.rs` (the initial shell) never calls anything in this module, `rune split`
//! extracts these functions and static descriptors once into `shared.<hash12>.wasm` with zero
//! duplication across feature chunks and zero presence in `app_bg.wasm`.

use rune::{Color, El, TextStyle, col, el, oklch, row, text};

/// Exercises `wasm-bindgen` / `js-sys` host-import rewriting (`externref`, `JsValue::clone`,
/// `Array::new_typed`, `Reflect::{set,get}`, and `wbg_cast` generic import shims via
/// `Closure::once_into_js`) solely from lazy split chunks (`settings` and `dashboard`), never from
/// `lib.rs`.
#[cfg(target_arch = "wasm32")]
#[inline(never)]
pub fn probe_host_interop(tag: &str) -> usize {
    use std::cell::Cell;
    use std::rc::Rc;

    use wasm_bindgen::JsValue;
    use wasm_bindgen::closure::Closure;

    let arr: js_sys::Array<JsValue> = js_sys::Array::new_typed();
    let val = JsValue::from_str(tag);
    arr.push(&val.clone());
    let len = usize::try_from(arr.length()).unwrap_or(0);
    let ok_get = usize::from(arr.get(0).as_string().as_deref() == Some(tag));

    let obj = js_sys::Object::new();
    let key = JsValue::from_str("tag");
    let ok_set = usize::from(js_sys::Reflect::set(&obj, &key, &val).unwrap_or(false));
    let ok_ref = usize::from(
        js_sys::Reflect::get(&obj, &key)
            .ok()
            .and_then(|v| v.as_string())
            .as_deref()
            == Some(tag),
    );

    let fired = Rc::new(Cell::new(false));
    let fired_cb = Rc::clone(&fired);
    let cb = Closure::once_into_js(move || fired_cb.set(true));
    let ok_cb = usize::from(
        cb.is_function()
            && js_sys::Function::from(cb).call0(&JsValue::NULL).is_ok()
            && fired.get(),
    );

    // Distinct chunk-only closure signature so `wasm-bindgen` emits a generic import shim
    // (`wbg_cast`) that `rune split` hoists onto `main` behind a `__rune_gen_*` wrapper.
    let math_cb: Box<dyn FnOnce(u32, u32) -> u32> =
        Box::new(|a: u32, b: u32| a.wrapping_mul(31).wrapping_add(b));
    let math_js = Closure::once_into_js(math_cb);
    let ok_gen = usize::from(
        math_js.is_function()
            && js_sys::Function::from(math_js)
                .call2(&JsValue::NULL, &7u32.into(), &13u32.into())
                .ok()
                .and_then(|v| v.as_f64())
                == Some(230.0),
    );

    len + ok_get + ok_set + ok_ref + ok_cb + ok_gen
}

/// Static metadata entry shared across the lazy `settings` and `dashboard` chunks.
#[derive(Clone, Copy, Debug)]
pub struct SharedDescriptor {
    pub id: &'static str,
    pub label: &'static str,
    pub owner_hint: &'static str,
}

/// Shared descriptor table placed in `shared.<hash12>.wasm` `.rodata`.
pub static SHARED_DESCRIPTORS: &[SharedDescriptor] = &[
    SharedDescriptor {
        id: "shared-card",
        label: "Section card shell",
        owner_hint: "shared.<hash12>.wasm",
    },
    SharedDescriptor {
        id: "shared-metrics",
        label: "KPI metric strip",
        owner_hint: "shared.<hash12>.wasm",
    },
    SharedDescriptor {
        id: "shared-kv",
        label: "Key/value audit table",
        owner_hint: "shared.<hash12>.wasm",
    },
    SharedDescriptor {
        id: "shared-pill",
        label: "Status badge pill",
        owner_hint: "shared.<hash12>.wasm",
    },
];

/// Theme tokens shared by lazy feature chunks.
#[derive(Clone, Copy)]
pub struct SharedColors {
    pub surface: Color,
    pub inset: Color,
    pub ink: Color,
    pub muted: Color,
    pub border: Color,
    pub accent: Color,
    pub ok: Color,
    pub warn: Color,
}

#[inline(never)]
pub fn shared_colors(dark: bool) -> SharedColors {
    if dark {
        SharedColors {
            surface: oklch(0.21, 0.01, 260.0),
            inset: oklch(0.16, 0.01, 260.0),
            ink: oklch(0.95, 0.0, 0.0),
            muted: oklch(0.70, 0.01, 260.0),
            border: oklch(0.32, 0.01, 260.0),
            accent: oklch(0.60, 0.16, 255.0),
            ok: oklch(0.68, 0.16, 150.0),
            warn: oklch(0.72, 0.16, 70.0),
        }
    } else {
        SharedColors {
            surface: oklch(1.0, 0.0, 0.0),
            inset: oklch(0.96, 0.006, 260.0),
            ink: oklch(0.20, 0.01, 260.0),
            muted: oklch(0.46, 0.01, 260.0),
            border: oklch(0.86, 0.01, 260.0),
            accent: oklch(0.52, 0.17, 255.0),
            ok: oklch(0.52, 0.16, 150.0),
            warn: oklch(0.60, 0.16, 70.0),
        }
    }
}

/// Renders a rounded status pill badge used by both `settings` and `dashboard`.
#[inline(never)]
pub fn shared_badge_pill(label: &str, accent: Color) -> El {
    row()
        .px(10.0)
        .h(22.0)
        .radius(11.0)
        .center_y()
        .fill(accent.alpha(0.18))
        .border(1.0, accent.alpha(0.5))
        .child(
            text(label.to_owned())
                .font(TextStyle::new(11.5, 600.0).mono())
                .color(accent),
        )
}

/// Renders a horizontal KPI metric strip used by both `settings` and `dashboard`.
#[inline(never)]
pub fn shared_metric_strip(
    key: &'static str,
    items: &[(&str, String, &str)],
    dark: bool,
) -> El {
    let c = shared_colors(dark);
    let mut strip = row().key(key).w_full().gap(10.0);
    for (label, value, detail) in items {
        strip = strip.child(
            col()
                .grow(1.0)
                .padding(12.0)
                .gap(4.0)
                .radius(8.0)
                .fill(c.inset)
                .border(1.0, c.border)
                .child(
                    text((*label).to_owned())
                        .font(TextStyle::new(11.5, 600.0))
                        .color(c.muted),
                )
                .child(
                    text(value.clone())
                        .font(TextStyle::new(17.0, 600.0).mono())
                        .color(c.ink),
                )
                .child(
                    text((*detail).to_owned())
                        .font(TextStyle::new(11.5, 400.0))
                        .color(c.muted),
                ),
        );
    }
    strip
}

/// Renders a structured key/value audit table used by both `settings` and `dashboard`.
#[inline(never)]
pub fn shared_kv_table(key: &'static str, rows: &[(&str, &str)], dark: bool) -> El {
    let c = shared_colors(dark);
    let mut table = col()
        .key(key)
        .w_full()
        .radius(8.0)
        .fill(c.inset)
        .border(1.0, c.border);
    for (idx, (k, v)) in rows.iter().enumerate() {
        let mut line = row()
            .w_full()
            .px(12.0)
            .py(8.0)
            .center_y()
            .gap(12.0)
            .child(
                text((*k).to_owned())
                    .font(TextStyle::new(12.5, 500.0))
                    .color(c.muted),
            )
            .child(el().grow(1.0))
            .child(
                text((*v).to_owned())
                    .font(TextStyle::new(12.5, 500.0).mono())
                    .color(c.ink),
            );
        if idx > 0 {
            line = line.border(1.0, c.border.alpha(0.35));
        }
        table = table.child(line);
    }
    table
}

/// Renders a framed section card with title, subtitle, trailing badge, and body slot.
#[inline(never)]
pub fn shared_section_card(
    key: &'static str,
    title: &str,
    subtitle: &str,
    badge: El,
    body: El,
    dark: bool,
) -> El {
    let c = shared_colors(dark);
    let header = row()
        .w_full()
        .center_y()
        .gap(10.0)
        .child(
            col()
                .grow(1.0)
                .gap(2.0)
                .child(
                    text(title.to_owned())
                        .font(TextStyle::new(16.0, 600.0))
                        .color(c.ink),
                )
                .child(
                    text(subtitle.to_owned())
                        .font(TextStyle::new(12.5, 400.0))
                        .color(c.muted)
                        .wrap(),
                ),
        )
        .child(badge);

    col()
        .key(key)
        .w_full()
        .padding(16.0)
        .gap(12.0)
        .radius(12.0)
        .fill(c.surface)
        .border(1.0, c.border)
        .child(header)
        .child(body)
}