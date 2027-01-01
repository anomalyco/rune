//! Element-tree JSON for headless snapshots.

use rune_json::{Value, json};

#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use crate::runtime::Runtime;

use super::r2;

fn r3(v: f32) -> f64 {
    (f64::from(v) * 1000.0).round() / 1000.0
}

#[cfg(any(test, feature = "test-hooks"))]
#[inline(always)]
#[doc(hidden)] pub fn tree_json<S>(rt: &Runtime<S>, real_t: f64) -> Value {
    tree_json_core(rt.core(), real_t)
}

fn shadow_json(s: &crate::el::Shadow) -> Value {
    json!({
        "x": r2(s.x),
        "y": r2(s.y),
        "blur": r2(s.blur),
        "spread": r2(s.spread),
        "color": s.color.hex(),
        "inset": s.inset,
    })
}

fn outline_json(o: &crate::el::Outline) -> Value {
    json!({
        "color": o.color.hex(),
        "width": r2(o.width),
        "offset": r2(o.offset),
    })
}

/// Serializes a simulated popup's retained elements translated into root parent-window logical
/// points for headless `--tree` output.
#[cfg(all(not(target_arch = "wasm32"), feature = "json"))]
#[doc(hidden)] pub fn popup_elements_json(
    rt: &crate::runtime::RuntimeCore,
    origin: (f32, f32),
    zoom: f32,
) -> Vec<Value> {
    elements_json_core(rt, origin, zoom)
}

fn elements_json_core(
    rt: &crate::runtime::RuntimeCore,
    (ox, oy): (f32, f32),
    zoom: f32,
) -> Vec<Value> {
    let identity = ox == 0.0 && oy == 0.0 && zoom == 1.0;
    let map_rect = |r: [f32; 4]| {
        if identity {
            r
        } else {
            [ox + r[0] * zoom, oy + r[1] * zoom, r[2] * zoom, r[3] * zoom]
        }
    };
    let map_y = |y: f32| if identity { y } else { oy + y * zoom };
    #[cfg(feature = "media")]
    let videos = rt.videos();
    let shadows = rt.presented_shadows_by_path();
    let outlines = rt.presented_outlines_by_path();
    let baselines = rt.presented_baselines_by_path();
    let ink_bounds = rt.presented_ink_bounds_by_path();
    // The pointer's shape (`Runtime::cursor`) and the element it is read from.
    let cursor = rt.cursor().css_name();
    let cursor_path = rt.cursor_path();
    rt.elements()
        .iter()
        .map(|e| {
            let secure = rt.element_is_secure(&e.path);
            let mut v = json!({
                "path": &e.path,
                "role": e.role,
                "rect": map_rect(e.rect).map(r2),
                "opacity": (e.opacity * 1000.0).round() / 1000.0,
                "layerOpacity": r3(e.layer_opacity),
                "scale": (e.scale * 10000.0).round() / 10000.0,
                "blur": r2(e.blur),
                "backdropBlur": r2(e.backdrop_blur),
                "radius": r2(e.radius),
                "focusable": e.focusable, "focused": e.focused,
                "focusVisible": e.focus_visible, "inert": e.inert,
                "loopPhase": e.loop_phase,
                "fill": e.fill.hex(),
            });
            if let Some(k) = &e.key {
                v["key"] = k.clone().into();
            }
            if let Some(ti) = &e.test_id {
                v["testId"] = ti.clone().into();
            }
            if !secure {
                if let Some(l) = &e.label {
                    v["label"] = l.clone().into();
                }
                if let Some(t) = &e.text {
                    v["text"] = t.clone().into();
                }
            }
            if let Some(c) = e.effective_fill {
                v["effectiveFill"] = c.hex().into();
            }
            if let Some(c) = e.border_color {
                v["borderColor"] = c.hex().into();
            }
            if let Some(ol) = outlines.get(&e.path) {
                v["outline"] = outline_json(ol);
            }
            if let Some(c) = e.text_color {
                v["color"] = c.hex().into();
            }
            if let Some(ts) = &e.text_style {
                let mut style = json!({
                    "size": r2(ts.size),
                    "weight": r2(ts.weight),
                    "lineHeight": r2(ts.line_height),
                    "tracking": r2(ts.tracking),
                    "italic": ts.italic,
                });
                if let Some(family) = &ts.family {
                    style["family"] = family.clone().into();
                }
                v["textStyle"] = style;
            }
            if !secure {
                if let Some(h) = &e.help {
                    v["help"] = h.clone().into();
                }
                if let Some(d) = &e.description {
                    v["description"] = d.clone().into();
                }
                if let Some(s) = &e.selected {
                    v["selected"] = s.clone().into();
                }
            }
            if let Some(l) = e.level {
                v["level"] = l.into();
            }
            if let Some(x) = e.expanded {
                v["expanded"] = x.into();
            }
            if e.item_selected {
                v["itemSelected"] = true.into();
            }
            if e.disabled {
                v["disabled"] = true.into();
            }
            if e.busy {
                v["busy"] = true.into();
            }
            if secure {
                v["secure"] = true.into();
            }
            if let Some(sz) = e.text_size && !secure {
                v["textSize"] = sz.map(r2).to_vec().into();
            }
            if let Some(&b) = baselines.get(&e.path) && !secure {
                v["baseline"] = r2(map_y(e.rect[1] + b * e.scale)).into();
            }
            if let Some(&ib) = ink_bounds.get(&e.path) && !secure {
                let k = e.scale;
                v["inkBounds"] = map_rect([
                    e.rect[0] + ib[0] * k,
                    e.rect[1] + ib[1] * k,
                    ib[2] * k,
                    ib[3] * k,
                ])
                .map(r2)
                .to_vec()
                .into();
            }
            if e.truncate {
                v["truncate"] = true.into();
            }
            if e.text_cut && !secure {
                v["textCut"] = true.into();
            }
            if e.clips {
                v["clips"] = true.into();
            }
            if e.rect.iter().zip(e.target.iter()).any(|(a, b)| (a - b).abs() > 0.01) {
                v["target"] = map_rect(e.target).map(r2).to_vec().into();
            }
            if e.moving {
                v["moving"] = true.into();
            }
            if e.exiting {
                v["exiting"] = true.into();
            }
            if e.hover > 0.001 {
                v["hover"] = r2(e.hover).into();
            }
            if e.press > 0.001 {
                v["press"] = r2(e.press).into();
            }
            if e.drag_out {
                v["dragOut"] = true.into();
            }
            if e.stuck.abs() > 0.001 {
                v["stuck"] = r2(e.stuck).into();
            }
            if e.stuck_xy[0].abs() > 0.001 || e.stuck_xy[1].abs() > 0.001 {
                v["stuckXy"] = e.stuck_xy.map(r2).to_vec().into();
            }
            if e.material_fallback {
                v["materialFallback"] = true.into();
            }
            if let Some(sh) = shadows.get(&e.path) {
                v["shadows"] = sh.iter().map(shadow_json).collect::<Vec<_>>().into();
            }
            if let Some(c) = e.caret && !secure {
                v["caret"] = map_rect(c).map(r2).to_vec().into();
            }
            if let Some(r) = e.edit_range && !secure {
                v["selection"] = r.to_vec().into();
            }
            #[cfg(feature = "media")]
            if let Some(video) = videos.get(&e.path) {
                v["video"] = video_json(video);
            }
            // On the one element the pointer's shape is read from: its own cursor, else the
            // nearest ancestor's, else `"default`".
            if cursor_path == Some(e.path.as_str()) {
                v["cursor"] = cursor.into();
            }
            v
        })
        .collect()
}

#[doc(hidden)] pub fn tree_json_core(rt: &crate::runtime::RuntimeCore, real_t: f64) -> Value {
    let cursor = rt.cursor().css_name();
    let els = elements_json_core(rt, (0.0, 0.0), 1.0);
    let mut warnings: Vec<String> = rt.key_warnings().map(<[String]>::to_vec).unwrap_or_default();
    warnings.extend(rt.overflow_warnings().into_iter().map(|w| w.message));
    let mut tree = json!({
        "t": real_t,
        "anim_t": rt.t,
        "viewport": [rt.viewport.0, rt.viewport.1],
        "scale": rt.env.scale,
        "dark_system": rt.env.system_dark,
        "reduced_motion": rt.reduced_motion,
        "time_scale": rt.time_scale,
        "animating": rt.animating,
        "elements": els,
        "warnings": warnings,
    });
    if rt.system_reduced_motion()
        || rt.system_reduced_transparency()
        || rt.system_increased_contrast()
    {
        let mut prefer = Vec::new();
        if rt.system_reduced_motion() {
            prefer.push(("reduce_motion".into(), true.into()));
        }
        if rt.system_reduced_transparency() {
            prefer.push(("reduce_transparency".into(), true.into()));
        }
        if rt.system_increased_contrast() {
            prefer.push(("increase_contrast".into(), true.into()));
        }
        tree["prefer"] = Value::Object(prefer);
    }
    if rt.system_text_scale().to_bits() != crate::platform::text_scale::DEFAULT.to_bits() {
        tree["text_scale"] = ((f64::from(rt.system_text_scale()) * 10000.0).round() / 10000.0).into();
    }
    if let Some(menu) = rt.popup_json() { tree["popupMenu"] = menu; }
    #[cfg(all(not(target_arch = "wasm32"), feature = "json"))]
    {
        let popups = rune_host::app::headless_run::headless_popup_trees();
        if !popups.is_empty() {
            tree["popups"] = popups
                .into_iter()
                .map(|p| {
                    json!({
                        "id": p.popup_id,
                        "host": p.host_id,
                        "rect": p.root_rect.map(r2),
                        "passive": p.passive,
                        "elements": p.elements,
                    })
                })
                .collect::<Vec<_>>()
                .into();
        }
    }
    if let Some(dialog) = rt.file_dialog_json() { tree["fileDialog"] = dialog; }
    if let Some(share) = rt.share_json() { tree["share"] = share; }
    if let Some(up) = rt.user_presence_json() { tree["userPresence"] = up; }
    // Where the input method's candidate window opens: the window's IME area, in view points.
    if let Some(area) = rt.ime_area { tree["imeArea"] = area.map(r2).to_vec().into(); }
    // The focused field's open composition, not yet part of its text.
    if rt.focused_index().is_none_or(|i| !rt.tree.node_is_secure(i))
        && let Some((text, cursor)) = rt.focused_preedit()
    {
        tree["preedit"] = json!({ "text": text, "cursor": cursor.map(|(a, b)| [a, b]) });
    }
    if let Some(title) = rt.semantic_view().window_title() { tree["title"] = title.into(); }
    if !rt.help_tooltip_is_secure()
        && let Some((text, rect)) = rt.help_tooltip()
    {
        tree["tooltip"] = json!({ "text": text, "rect": rect.map(r2) });
    }
    // Where the pointer is and the shape the shell shows for it: `"default`" over an element
    // that sets none (and inherits none) and outside the window.
    if let Some((x, y)) = rt.pointer() { tree["pointer"] = json!({ "at": [r2(x), r2(y)], "cursor": cursor }); }
    let mut secure_a11y = crate::runtime::HashSet::default();
    for (i, n) in rt.tree.walk_nodes() {
        if rt.tree.node_is_secure(i) {
            secure_a11y.insert(crate::a11y::tree::element_id(n.id).0);
        }
    }
    if rt.help_tooltip_is_secure() {
        secure_a11y.insert(crate::a11y::tree::TOOLTIP.0);
    }
    tree["accessibility"] =
        crate::a11y::dump::json_redacted(&rt.accessibility_tree(), false, &secure_a11y);
    tree
}

#[cfg(feature = "media")]
fn video_json(v: &crate::video::Snapshot) -> Value {
    use crate::PlayerState;
    let (state, error) = match &v.state {
        PlayerState::Loading => ("loading", None),
        PlayerState::Ready => ("ready", None),
        PlayerState::Playing => ("playing", None),
        PlayerState::Ended => ("ended", None),
        PlayerState::Failed(e) => ("failed", Some(e.clone())),
        _ => ("unknown", None),
    };
    let mut out = json!({
        "kind": match v.kind { crate::video::Kind::Video => "video", crate::video::Kind::Audio => "audio" },
        "state": state,
        "time": (v.time * 1000.0).round() / 1000.0,
        "duration": v.duration.map(|d| (d * 1000.0).round() / 1000.0),
        "size": v.size.map(|(w, h)| [w, h]),
        "rate": v.rate,
        "looping": v.looping,
        "muted": v.muted,
    });
    if let Some(e) = error { out["error"] = e.into(); }
    out
}
