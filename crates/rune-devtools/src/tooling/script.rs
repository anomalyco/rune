//! Parsing a `--script`'s JSON into input events.
//!
//! Key input rules:
//! - `"type"` steps send character key events to the currently focused element and ignore `"key"`
//!   as a typing target; focus the element first with `"tap"` or `"focus_key"`.
//! - `"key"` and `"key-up"` steps use `"cmd": true` for cross-platform primary shortcuts
//!   (Command on macOS/iOS, Control on Linux/Windows) and `"ctrl": true` for physical Control only.

use super::*;

#[path = "script/payloads.rs"]
#[doc(hidden)] pub mod payloads;
#[cfg_attr(not(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks")), allow(unused_imports))]
#[doc(hidden)] pub use payloads::{parse_prefer_event, parse_text_scale_event};
use payloads::{parse_clipboard_payload, parse_pointer_telemetry, parse_service, parse_share, paste_content};

/// The longest moment a script may name: a day. A finite `1e300` would otherwise reach a
/// `Duration::from_secs_f64` or ask for an unbounded run.
#[doc(hidden)] pub const MAX_SCRIPT_SECS: f64 = 86_400.0;

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn parse_script(list: Value) -> Vec<Ev> {
    try_parse_script(list).unwrap_or_else(|e| panic!("invalid test script: {e}"))
}

#[doc(hidden)] pub fn try_parse_script(list: Value) -> Result<Vec<Ev>, String> {
    try_parse_script_bounded(list, None, true)
}

/// Parses a script event array while charging every gesture/text expansion against `max_events`
/// BEFORE allocating, and optionally forbidding filesystem reads (`allow_file_io == false`).
#[doc(hidden)] pub fn try_parse_script_bounded(
    list: Value,
    max_events: Option<usize>,
    allow_file_io: bool,
) -> Result<Vec<Ev>, String> {
    let Some(items) = list.into_array() else {
        return Err("script must be an array of events or {\"events\": [...]}".into());
    };
    if let Some(limit) = max_events
        && items.len() > limit
    {
        return Err(format!(
            "input expanded to {} events, exceeding the {limit}-event limit",
            items.len()
        ));
    }
    let mut out = Vec::new();
    for e in items {
        eased_input::check_event_budget(out.len(), 0, max_events)?;
        let t = e["t"].as_f64().unwrap_or(0.0);
        if !(t.is_finite() && (0.0..=MAX_SCRIPT_SECS).contains(&t)) {
            return Err(format!("a script event's \"t\" must be between 0 and {MAX_SCRIPT_SECS} seconds: {t}"));
        }
        if let Some(raw_window) = e.get("window") && !raw_window.is_null() {
            let key = raw_window
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "a script event's \"window\" must be a non-empty window key string".to_owned())?;
            out.push(Ev { t, kind: Kind::SelectWindow(key.to_owned()), pos: Pos::Rel(0.0, 0.0) });
            let is_switch_only = e.as_object().is_some_and(|obj| {
                obj.iter().all(|(k, _)| k == "t" || k == "window" || (k == "type" && e["type"] == "window"))
            });
            if is_switch_only {
                continue;
            }
        }
        if e["type"] == "window" {
            let key = e["window"]
                .as_str()
                .or_else(|| e["key"].as_str())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "a \"window\" event needs a non-empty \"window\" or \"key\"".to_owned())?;
            out.push(Ev { t, kind: Kind::SelectWindow(key.to_owned()), pos: Pos::Rel(0.0, 0.0) });
            continue;
        }
        if let Some(focused) = e["focus"].as_bool() {
            out.push(Ev { t, kind: Kind::Focus(focused), pos: Pos::Rel(0.0, 0.0) });
            continue;
        }
        if let Some(raw_key) = e.get("focus_key") && !raw_key.is_null() {
            let key = raw_key
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "a script event's \"focus_key\" must be a non-empty element key string".to_owned())?;
            let ring = match e.get("ring") {
                None | Some(Value::Null) => true,
                Some(v) => v.as_bool().ok_or_else(|| "a script event's \"ring\" must be a boolean".to_owned())?,
            };
            if let Some(wait_s) = parse_wait_s(e.get("wait_s"))? {
                out.push(Ev { t, kind: Kind::AwaitKey { key: key.to_owned(), wait_s }, pos: Pos::Rel(0.0, 0.0) });
            }
            out.push(Ev { t, kind: Kind::FocusKey { key: key.to_owned(), ring }, pos: Pos::Rel(0.0, 0.0) });
            continue;
        }
        if let Some(item) = e["menu"].as_str() {
            out.push(Ev { t, kind: Kind::Menu(item.into()), pos: Pos::Rel(0.0, 0.0) });
            continue;
        }
        if e["reopen"].as_bool() == Some(true) {
            out.push(Ev { t, kind: Kind::Reopen, pos: Pos::Rel(0.0, 0.0) });
            continue;
        }
        if e["clipboard_change"].as_bool() == Some(true) {
            out.push(Ev { t, kind: Kind::ClipboardChange, pos: Pos::Rel(0.0, 0.0) });
            continue;
        }
        if let Some(power) = e["power"].as_str() {
            let event = match power {
                "sleep" | "will-sleep" | "will_sleep" => rune_host::app::shell_hooks::PowerEvent::WillSleep,
                "wake" | "did-wake" | "did_wake" => rune_host::app::shell_hooks::PowerEvent::DidWake {
                    user: e["user"].as_bool().unwrap_or(true),
                },
                "dark-wake" | "dark_wake" => rune_host::app::shell_hooks::PowerEvent::DidWake { user: false },
                "lock" | "screen-locked" | "screen_locked" => rune_host::app::shell_hooks::PowerEvent::ScreenLocked,
                "unlock" | "screen-unlocked" | "screen_unlocked" => rune_host::app::shell_hooks::PowerEvent::ScreenUnlocked,
                "session-active" | "session_active" => rune_host::app::shell_hooks::PowerEvent::SessionActive,
                "session-inactive" | "session_inactive" => rune_host::app::shell_hooks::PowerEvent::SessionInactive,
                other => return Err(format!("unknown power event {other:?}; expected sleep, wake, dark-wake, lock, unlock, session-active, or session-inactive")),
            };
            out.push(Ev { t, kind: Kind::Power(event), pos: Pos::Rel(0.0, 0.0) });
            continue;
        }
        if e["close_request"].as_bool() == Some(true) {
            out.push(Ev { t, kind: Kind::CloseRequest, pos: Pos::Rel(0.0, 0.0) });
            continue;
        }
        if let Some(qr) = e.get("quit_request") {
            let parse_reason = |s: &str| match s {
                "user" => Ok(crate::QuitReason::User),
                "update" => Ok(crate::QuitReason::Update),
                "session_end" | "session-end" => Ok(crate::QuitReason::SessionEnd),
                "unknown" => Ok(crate::QuitReason::Unknown),
                other => Err(format!("unknown quit_request reason {other:?}; expected user, update, session_end, or unknown")),
            };
            if qr.as_bool() == Some(true) {
                let reason = e["reason"].as_str().map(parse_reason).transpose()?;
                out.push(Ev { t, kind: Kind::QuitRequest(reason), pos: Pos::Rel(0.0, 0.0) });
                continue;
            }
            if let Some(s) = qr.as_str() {
                out.push(Ev { t, kind: Kind::QuitRequest(Some(parse_reason(s)?)), pos: Pos::Rel(0.0, 0.0) });
                continue;
            }
        }
        if let Some(url) = e["open_url"].as_str() {
            out.push(Ev { t, kind: Kind::OpenUrl(url.into()), pos: Pos::Rel(0.0, 0.0) });
            continue;
        }
        if let Some(files) = e.get("open_files") {
            let paths: Vec<std::path::PathBuf> = files.as_array()
                .ok_or_else(|| "open_files needs an array of path strings, like [\"a.txt\"]".to_owned())?
                .iter()
                .map(|p| p.as_str().map(std::path::PathBuf::from).ok_or_else(|| "open_files entries must be strings".to_owned()))
                .collect::<Result<_, _>>()?;
            out.push(Ev { t, kind: Kind::OpenFiles(paths), pos: Pos::Rel(0.0, 0.0) });
            continue;
        }
        if let Some(svc) = e.get("service") {
            let (message, input) = parse_service(svc)?;
            out.push(Ev { t, kind: Kind::Service { message, input }, pos: Pos::Rel(0.0, 0.0) });
            continue;
        }
        if let Some(share) = e.get("share") {
            let content = parse_share(share)?;
            out.push(Ev { t, kind: Kind::Share(content), pos: Pos::Rel(0.0, 0.0) });
            continue;
        }
        if e.get("prefer").is_some() || e.get("text_scale").is_some() {
            if let Some(obj) = e.as_object() {
                for (key, _) in obj {
                    if !matches!(key.as_str(), "t" | "window" | "prefer" | "text_scale") {
                        return Err(format!("unknown key {key:?} in preference script event"));
                    }
                }
            }
            if let Some(pref) = e.get("prefer") {
                out.push(Ev { t, kind: Kind::Prefer(parse_prefer_event(pref)?), pos: Pos::Rel(0.0, 0.0) });
            }
            if let Some(scale) = e.get("text_scale") {
                out.push(Ev { t, kind: Kind::TextScale(parse_text_scale_event(scale)?), pos: Pos::Rel(0.0, 0.0) });
            }
            continue;
        }
        if let Some(chord) = e["physical"].as_str() {
            let chord: rune_el::shortcuts::Shortcut = chord.parse().map_err(|e: rune_el::shortcuts::ShortcutError| e.to_string())?;
            let repeat = e["repeat"].as_bool().unwrap_or(false);
            for pressed in [true, false] {
                out.push(Ev { t, kind: Kind::Physical(crate::PhysicalInput::Key {
                    key: chord.physical_key(), mods: chord.modifiers(), pressed, repeat: repeat && pressed, text: None, consumed_mods: Default::default(),
                }), pos: Pos::Rel(0.0, 0.0) });
            }
            // Then the modifiers come up, as on a real keyboard, so nothing stays held.
            if chord.modifiers() != Mods::default() {
                out.push(Ev { t, kind: Kind::Physical(crate::PhysicalInput::Modifiers(Mods::default())), pos: Pos::Rel(0.0, 0.0) });
            }
            continue;
        }
        // `{"modifier": "ShiftRight", "down": true, "mods": "ctrl+shift"}`: one modifier key going
        // down or up on its own, with the flags after it (Ctrl+Right Shift's direction chord).
        if let Some(name) = e["modifier"].as_str() {
            use rune_el::shortcuts::PhysicalKeyCode as Code;
            let key = match name {
                "ShiftLeft" => Code::ShiftLeft,
                "ShiftRight" => Code::ShiftRight,
                "ControlLeft" => Code::ControlLeft,
                "ControlRight" => Code::ControlRight,
                "AltLeft" => Code::AltLeft,
                "AltRight" => Code::AltRight,
                other => return Err(format!("unknown modifier key {other:?}")),
            };
            let mut mods = Mods::default();
            for part in e["mods"].as_str().unwrap_or("").split('+').filter(|p| !p.is_empty()) {
                match part {
                    "shift" => mods.shift = true,
                    "ctrl" | "control" => { mods.ctrl = true; if !cfg!(target_os = "macos") { mods.cmd = true; } }
                    "alt" => mods.alt = true,
                    other => return Err(format!("unknown modifier {other:?} in mods")),
                }
            }
            let pressed = e["down"].as_bool().unwrap_or(true);
            out.push(Ev { t, kind: Kind::Physical(crate::PhysicalInput::Key { key, mods, pressed, repeat: false, text: None, consumed_mods: Default::default() }), pos: Pos::Rel(0.0, 0.0) });
            out.push(Ev { t, kind: Kind::Physical(crate::PhysicalInput::Modifiers(mods)), pos: Pos::Rel(0.0, 0.0) });
            continue;
        }
        // `{"hold": "alt"}` holds modifiers down until `{"hold": ""}` lets them go, as the window
        // reports them (`App::on_modifiers`): an Alt-hold reveal.
        if let Some(held) = e["hold"].as_str() {
            let mut mods = Mods::default();
            for part in held.split('+').filter(|p| !p.is_empty()) {
                match part {
                    "shift" => mods.shift = true,
                    "ctrl" | "control" => mods.ctrl = true,
                    "alt" | "option" => mods.alt = true,
                    "super" | "logo" | "win" => mods.logo = true,
                    "cmd" => mods.cmd = true,
                    other => return Err(format!("unknown modifier {other:?} in hold")),
                }
            }
            out.push(Ev { t, kind: Kind::Physical(crate::PhysicalInput::Modifiers(mods)), pos: Pos::Rel(0.0, 0.0) });
            continue;
        }
        if let Some(shortcut) = e["shortcut"].as_str() {
            let shortcut = shortcut.parse().map_err(|e: rune_el::shortcuts::ShortcutError| e.to_string())?;
            out.push(Ev { t, kind: Kind::Shortcut(shortcut), pos: Pos::Rel(0.0, 0.0) });
            continue;
        }
        if let Some(clip) = e.get("clipboard") && !clip.is_null() {
            eased_input::check_event_budget(out.len(), 1, max_events)?;
            out.push(Ev { t, kind: Kind::Clipboard(parse_clipboard_payload(clip, allow_file_io)?), pos: Pos::Rel(0.0, 0.0) });
            continue;
        }
        if !e["paste"].is_null() {
            eased_input::check_event_budget(out.len(), 1, max_events)?;
            let paste = if e["paste"].is_string() { json!({ "text": &e["paste"] }) } else { e["paste"].clone() };
            out.push(Ev { t, kind: Kind::Paste(paste_content(&paste, allow_file_io)?), pos: Pos::Rel(0.0, 0.0) });
            continue;
        }
        if parse_files(&e, t, &mut out)? { continue; }
        if e["type"] == "shortcut" {
            let chord = e["chord"].as_str()
                .ok_or_else(|| "a \"shortcut\" event needs a \"chord\", like \"cmd+space\"".to_owned())?;
            let chord = chord.parse().map_err(|e: rune_el::shortcuts::ShortcutError| e.to_string())?;
            out.push(Ev { t, kind: Kind::Shortcut(chord), pos: Pos::Rel(0.0, 0.0) });
            continue;
        }
        let pos = if let Some(k) = e["key"].as_str() {
            Pos::Key(k.to_owned())
        } else if let (Some(x), Some(y)) = (e["x"].as_f64(), e["y"].as_f64()) {
            Pos::Xy(x as f32, y as f32)
        } else {
            Pos::Rel(0.0, 0.0)
        };
        let wait_s = parse_wait_s(e.get("wait_s"))?;
        if e["type"] == "wait" {
            let key = e["key"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "a \"wait\" event needs a non-empty \"key\"".to_owned())?;
            let wait_s = wait_s
                .ok_or_else(|| "a \"wait\" event needs a positive \"wait_s\"".to_owned())?;
            out.push(Ev { t, kind: Kind::AwaitKey { key: key.to_owned(), wait_s }, pos: Pos::Rel(0.0, 0.0) });
            continue;
        }
        if let (Pos::Key(key), Some(wait_s)) = (&pos, wait_s) {
            out.push(Ev { t, kind: Kind::AwaitKey { key: key.clone(), wait_s }, pos: Pos::Rel(0.0, 0.0) });
        }
        let ty = e["type"].as_str().unwrap_or("tap");
        // `"button": "middle"` (or "back", "forward", "secondary") presses with another button.
        let button = match e["button"].as_str().unwrap_or("primary") {
            "primary" => crate::PointerButton::Primary,
            "secondary" => crate::PointerButton::Secondary,
            "middle" => crate::PointerButton::Middle,
            "back" => crate::PointerButton::Back,
            "forward" => crate::PointerButton::Forward,
            other => return Err(format!("unknown button {other}")),
        };
        let telemetry = if matches!(
            ty,
            "move" | "down" | "up" | "secondary-down" | "secondary-up" | "secondary-click"
                | "tap" | "click" | "drag"
        ) {
            parse_pointer_telemetry(&e, None)?
        } else {
            None
        };
        let move_kind = PointerStep::Move.into_kind(telemetry);
        let (down_step, up_step) = match button {
            crate::PointerButton::Primary => (PointerStep::Down, PointerStep::Up),
            crate::PointerButton::Secondary => (PointerStep::SecondaryDown, PointerStep::SecondaryUp),
            b => (PointerStep::ButtonDown(b), PointerStep::ButtonUp(b)),
        };
        let (down, up) = (down_step.into_kind(telemetry), up_step.into_kind(telemetry));
        // A gesture at an element or point moves the pointer there first.
        let gesture_at = |out: &mut Vec<Ev>, pos: &Pos| if !matches!(pos, Pos::Rel(..)) { out.push(Ev { t, kind: Kind::Move, pos: pos.clone() }) };
        match ty {
            "move" => {
                if let Some(raw_samples) = e.get("samples").filter(|v| !v.is_null()) {
                    let samples = raw_samples
                        .as_array()
                        .filter(|arr| !arr.is_empty())
                        .ok_or_else(|| "move \"samples\" must be a non-empty array of sample objects".to_owned())?;
                    eased_input::check_event_budget(out.len(), samples.len(), max_events)?;
                    for sample in samples {
                        if !sample.is_object() {
                            return Err("move \"samples\" entries must be JSON objects".into());
                        }
                        let dt = script_secs(sample, "dt", 0.0)?;
                        let sample_pos = if let Some(k) = sample["key"].as_str() {
                            Pos::Key(k.to_owned())
                        } else if let (Some(x), Some(y)) = (sample["x"].as_f64(), sample["y"].as_f64()) {
                            Pos::Xy(x as f32, y as f32)
                        } else {
                            pos.clone()
                        };
                        let sample_tel = parse_pointer_telemetry(sample, telemetry)?;
                        out.push(Ev {
                            t: t + dt,
                            kind: PointerStep::Move.into_kind(sample_tel),
                            pos: sample_pos,
                        });
                    }
                } else {
                    out.push(Ev { t, kind: move_kind, pos });
                }
            }
            "down" => {
                out.push(Ev { t, kind: move_kind, pos: pos.clone() });
                out.push(Ev { t, kind: down, pos });
            }
            "up" => out.push(Ev { t, kind: up, pos }),
            "secondary-down" => out.push(Ev { t, kind: PointerStep::SecondaryDown.into_kind(telemetry), pos }),
            "secondary-up" => out.push(Ev { t, kind: PointerStep::SecondaryUp.into_kind(telemetry), pos }),
            "secondary-click" => {
                out.push(Ev { t, kind: PointerStep::SecondaryDown.into_kind(telemetry), pos: pos.clone() });
                out.push(Ev { t: t + script_secs(&e, "hold", 0.08)?, kind: PointerStep::SecondaryUp.into_kind(telemetry), pos });
            }
            "tap" | "click" => {
                out.push(Ev { t, kind: move_kind, pos: pos.clone() });
                out.push(Ev { t, kind: down, pos });
                out.push(Ev { t: t + script_secs(&e, "hold", 0.08)?, kind: up, pos: Pos::Rel(0.0, 0.0) });
            }
            "double-click" | "double-tap" | "triple-click" => {
                // Two (three) presses `gap` apart (default 0.15 s), inside the default double-click interval.
                let hold = script_secs(&e, "hold", 0.06)?;
                let gap = script_secs(&e, "gap", 0.15)?.max(hold + 0.01);
                let presses = if ty == "triple-click" { 3 } else { 2 };
                eased_input::check_event_budget(out.len(), presses * 3, max_events)?;
                for start in (0..presses).map(|k| t + gap * k as f64) {
                    out.push(Ev { t: start, kind: Kind::Move, pos: pos.clone() });
                    out.push(Ev { t: start, kind: Kind::Down, pos: pos.clone() });
                    out.push(Ev { t: start + hold, kind: Kind::Up, pos: Pos::Rel(0.0, 0.0) });
                }
            }
            "drag" => {
                let (dur, steps) = eased_input::gesture_steps(e["dur"].as_f64().unwrap_or(0.3), "drag")?;
                eased_input::check_event_budget(out.len(), steps.saturating_add(3), max_events)?;
                let to = match e.get("to") {
                    Some(v) if !v.is_null() => {
                        if e.get("dx").is_some_and(|v| !v.is_null()) || e.get("dy").is_some_and(|v| !v.is_null()) {
                            return Err("drag takes either \"to\" or \"dx\"/\"dy\", not both".into());
                        }
                        let key = v.as_str().filter(|s| !s.is_empty())
                            .ok_or_else(|| "drag \"to\" must be a non-empty element key".to_owned())?;
                        Some(key.to_owned())
                    }
                    _ => None,
                };
                let dx = e["dx"].as_f64().unwrap_or(0.0) as f32;
                let dy = e["dy"].as_f64().unwrap_or(0.0) as f32;
                out.push(Ev { t, kind: move_kind.clone(), pos: pos.clone() });
                out.push(Ev { t, kind: down, pos });
                for s in 1..=steps {
                    let f = s as f32 / steps as f32;
                    // Ease in-out so the hand starts and stops gently.
                    let f = f * f * (3.0 - 2.0 * f);
                    let step_pos = match &to {
                        Some(key) => Pos::Toward(key.clone(), f),
                        None => Pos::Rel(dx * f, dy * f),
                    };
                    out.push(Ev {
                        t: t + dur * s as f64 / steps as f64,
                        kind: move_kind.clone(),
                        pos: step_pos,
                    });
                }
                let end_pos = match to {
                    Some(key) => Pos::Toward(key, 1.0),
                    None => Pos::Rel(dx, dy),
                };
                out.push(Ev { t: t + dur + 0.02, kind: up, pos: end_pos });
            }
            // Sends character key events to whichever element currently holds focus.
            // Does not focus or target `pos` / `"key"`; scripts must `"tap"` or `"focus_key"` first.
            "type" => {
                let text = e["text"].as_str().unwrap_or("");
                let every = script_secs(&e, "every", 0.035)?;
                eased_input::check_event_budget(out.len(), text.chars().count(), max_events)?;
                for (k, c) in text.chars().enumerate() {
                    let ev = KeyEvent { key: Key::Text(c.to_string()), mods: Mods::default() };
                    out.push(Ev { t: t + every * k as f64, kind: Kind::Key(ev, false), pos: Pos::Rel(0.0, 0.0) });
                }
            }
            "key" | "key-up" => {
                let name = e["name"].as_str().unwrap_or("");
                let mods = script_mods(&e);
                let key = if mods.cmd && name.len() == 1 {
                    Key::Command(name.chars().next().unwrap().to_ascii_lowercase())
                } else {
                    key_named(name).ok_or_else(|| format!("unknown key {name}"))?
                };
                let repeat = e["repeat"].as_bool().unwrap_or(false);
                // `"code"` names a press's physical key (`"7"` for `⌘⇧7`), with a `Tx::key_base`; it comes back up straight after.
                if let Some(code) = e["code"].as_str() {
                    let code = match crate::input::key_table::physical_key_from_dom(code) {
                        Some(k) => k,
                        None => code.parse::<rune_el::shortcuts::Shortcut>().map_err(|e| e.to_string())?.physical_key(),
                    };
                    let base = script_key_base(&e, name, mods);
                    let press = |pressed| crate::PhysicalInput::Key { key: code, mods, pressed, repeat: repeat && pressed, text: None, consumed_mods: Default::default() };
                    if ty == "key-up" {
                        out.push(Ev { t, kind: Kind::PhysicalKey(press(false), KeyEvent { key, mods }, base), pos: Pos::Rel(0.0, 0.0) });
                    } else {
                        out.push(Ev { t, kind: Kind::PhysicalKey(press(true), KeyEvent { key, mods }, base), pos: Pos::Rel(0.0, 0.0) });
                        out.push(Ev { t, kind: Kind::Physical(press(false)), pos: Pos::Rel(0.0, 0.0) });
                    }
                    continue;
                }
                let kind = if ty == "key-up" { Kind::KeyUp(KeyEvent { key, mods }) } else { Kind::Key(KeyEvent { key, mods }, repeat) };
                out.push(Ev { t, kind, pos: Pos::Rel(0.0, 0.0) });
            }
            "wheel" => {
                // One delta, unlike "scroll"'s eased swipe, with modifiers and a phase.
                let d = |k: &str| e[k].as_f64().unwrap_or(0.0) as f32;
                let momentum = match e.get("momentum") {
                    None | Some(Value::Null) => None,
                    Some(v) => Some(v.as_bool().ok_or_else(|| "wheel \"momentum\" must be a boolean".to_owned())?),
                };
                let time = match e.get("time") {
                    None | Some(Value::Null) => None,
                    Some(v) => Some(
                        v.as_f64()
                            .filter(|s| s.is_finite() && *s >= 0.0)
                            .ok_or_else(|| "wheel \"time\" must be a finite non-negative number of seconds".to_owned())?,
                    ),
                };
                let phase = script_phase(&e)?;
                gesture_at(&mut out, &pos);
                let mut ev = crate::WheelEvent::new(d("dx"), d("dy"))
                    .mods(script_mods(&e))
                    .phase(phase)
                    .precise(e["precise"].as_bool().unwrap_or(true))
                    .notch(e["notch"].as_bool().unwrap_or(false))
                    .time(time);
                if let Some(m) = momentum { ev = ev.momentum(m); }
                out.push(Ev { t, kind: Kind::WheelEvent(ev), pos });
            }
            "magnify" => {
                gesture_at(&mut out, &pos);
                let ev = crate::MagnifyEvent::new(e["delta"].as_f64().unwrap_or(0.0) as f32).phase(script_phase(&e)?);
                out.push(Ev { t, kind: Kind::Magnify(ev), pos });
            }
            "rotate" => {
                gesture_at(&mut out, &pos);
                let ev = crate::RotateEvent::new(e["degrees"].as_f64().unwrap_or(0.0) as f32).phase(script_phase(&e)?);
                out.push(Ev { t, kind: Kind::Rotate(ev), pos });
            }
            "smart-magnify" => {
                gesture_at(&mut out, &pos);
                out.push(Ev { t, kind: Kind::SmartMagnify, pos });
            }
            "clipboard" => {
                eased_input::check_event_budget(out.len(), 1, max_events)?;
                out.push(Ev { t, kind: Kind::Clipboard(paste_content(&e, allow_file_io)?), pos: Pos::Rel(0.0, 0.0) });
            }
            "paste" => {
                eased_input::check_event_budget(out.len(), 1, max_events)?;
                out.push(Ev { t, kind: Kind::Paste(paste_content(&e, allow_file_io)?), pos: Pos::Rel(0.0, 0.0) });
            }
            // What an input method composes (`preedit`, its caret or selection as a byte range in
            // `cursor`), commits, or takes back to convert again (`select`, a byte range of the
            // field's text), as the platform's IME hands it to the focused field or caret.
            "ime" => {
                let ime = match (e["commit"].as_str(), e["preedit"].as_str()) {
                    _ if e["select"].is_array() => {
                        let at = |i: usize| e["select"][i].as_u64().unwrap_or(0) as usize;
                        crate::Ime::Select(at(0)..at(1))
                    }
                    (Some(text), _) => crate::Ime::Commit(text.to_owned()),
                    (None, Some(text)) => {
                        let at = |i: usize| e["cursor"][i].as_u64().map(|n| n as usize);
                        // `clauses`: `[[start, end], [start, end, true]]`, byte ranges, `true` for the one being converted.
                        let clauses = e["clauses"].as_array().into_iter().flatten().filter_map(|c| {
                            let (a, b) = (c[0].as_u64()? as usize, c[1].as_u64()? as usize);
                            let clause = crate::Clause::new(a..b);
                            Some(if c[2].as_bool() == Some(true) { clause.target() } else { clause })
                        }).collect();
                        crate::Ime::Preedit(text.to_owned(), at(0).zip(at(1)), clauses)
                    }
                    (None, None) => return Err("an ime event needs a \"commit\", a \"preedit\" (\"\" ends a composition) or a \"select\"".into()),
                };
                out.push(Ev { t, kind: Kind::Ime(ime), pos: Pos::Rel(0.0, 0.0) });
            }
            "scroll" => eased_input::swipe(&mut out, &e, t, pos, max_events)?,
            "resize" => eased_input::resize(&mut out, &e, t, max_events)?,
            "pointer-motion" => {
                let dx = e["dx"].as_f64().unwrap_or(0.0) as f32;
                let dy = e["dy"].as_f64().unwrap_or(0.0) as f32;
                out.push(Ev { t, kind: Kind::PointerMotion(dx, dy), pos: Pos::Rel(0.0, 0.0) });
            }
            "pointer-leave" => out.push(Ev { t, kind: Kind::PointerLeave, pos: Pos::Rel(0.0, 0.0) }),
            "fling" => {
                let v = |k: &str| e[k].as_f64().unwrap_or(0.0) as f32;
                out.push(Ev { t, kind: Kind::Fling(v("vx"), v("v")), pos });
            }
            "menu-pick" => {
                let id = e["id"].as_str().ok_or_else(|| "menu-pick needs an \"id\"".to_owned())?;
                out.push(Ev { t, kind: Kind::PopupMenu(Some(id.into())), pos: Pos::Rel(0.0, 0.0) });
            }
            "menu-cancel" => out.push(Ev { t, kind: Kind::PopupMenu(None), pos: Pos::Rel(0.0, 0.0) }),
            "file-dialog" => {
                let checked = match e.get("checked") {
                    None => None,
                    Some(cs) => Some(cs.as_array()
                        .ok_or_else(|| "file-dialog \"checked\" must be an array of strings".to_owned())?
                        .iter()
                        .map(|c| c.as_str().map(str::to_owned).ok_or_else(|| "file-dialog \"checked\" entries must be strings".to_owned()))
                        .collect::<Result<Vec<_>, _>>()?),
                };
                let kind = match (e.get("path"), e.get("paths"), checked) {
                    (Some(_), Some(_), _) => return Err("file-dialog takes either \"path\" or \"paths\", not both".into()),
                    (Some(p), None, None) => Kind::FileDialog(Some(p.as_str().ok_or_else(|| "file-dialog \"path\" must be a string".to_owned())?.into())),
                    (Some(p), None, Some(checked)) => Kind::FileDialogChoice(rune_el::file_dialog::FileDialogChoice::new(
                        vec![p.as_str().ok_or_else(|| "file-dialog \"path\" must be a string".to_owned())?.into()], None, checked,
                    )),
                    (None, Some(ps), checked) => {
                        let paths: Vec<std::path::PathBuf> = ps.as_array()
                            .ok_or_else(|| "file-dialog \"paths\" must be an array of strings".to_owned())?
                            .iter()
                            .map(|p| p.as_str().map(std::path::PathBuf::from).ok_or_else(|| "file-dialog \"paths\" entries must be strings".to_owned()))
                            .collect::<Result<_, _>>()?;
                        match checked {
                            None => Kind::FileDialogFiles(paths),
                            Some(checked) => Kind::FileDialogChoice(rune_el::file_dialog::FileDialogChoice::new(paths, None, checked)),
                        }
                    }
                    (None, None, _) => return Err("file-dialog needs a \"path\" or \"paths\" (file-dialog-cancel cancels)".into()),
                };
                out.push(Ev { t, kind, pos: Pos::Rel(0.0, 0.0) });
            }
            "file-dialog-cancel" => out.push(Ev { t, kind: Kind::FileDialog(None), pos: Pos::Rel(0.0, 0.0) }),
            "user-presence" => {
                let status = e["status"].as_str().ok_or_else(|| "user-presence needs a \"status\"".to_owned())?;
                let message = match e.get("message") {
                    None => None,
                    Some(m) => Some(m.as_str().ok_or_else(|| "user-presence \"message\" must be a string".to_owned())?),
                };
                let outcome = match status {
                    "ok" => Ok(()),
                    "cancelled" | "cancel" => Err(crate::UserPresenceError::Cancelled),
                    "unavailable" => Err(crate::UserPresenceError::Unavailable),
                    "not-enrolled" => Err(crate::UserPresenceError::NotEnrolled),
                    "locked-out" => Err(crate::UserPresenceError::LockedOut),
                    "timeout" => Err(crate::UserPresenceError::Failed(message.unwrap_or("authentication timed out").into())),
                    "failed" => Err(crate::UserPresenceError::Failed(message.unwrap_or("user presence verification failed").into())),
                    other => return Err(format!("unknown user-presence status {other:?}")),
                };
                out.push(Ev { t, kind: Kind::UserPresence(outcome), pos: Pos::Rel(0.0, 0.0) });
            }
            "user-presence-cancel" => out.push(Ev { t, kind: Kind::UserPresence(Err(crate::UserPresenceError::Cancelled)), pos: Pos::Rel(0.0, 0.0) }),
            "mark" => {
                let name = e["name"].as_str().filter(|n| !n.is_empty())
                    .ok_or_else(|| "a mark needs a \"name\"".to_owned())?;
                out.push(Ev { t, kind: Kind::Mark(name.to_owned()), pos });
            }
            other => return Err(format!("unknown event type {other}")),
        }
    }
    eased_input::check_event_budget(out.len(), 0, max_events)?;
    // IEEE-754 total-order key matching `f64::total_cmp` (same mapping as `f32_sort_key`).
    rune_core::sort::sort_by_u64_key_stable(&mut out, |ev| {
        let bits = ev.t.to_bits();
        let mask = if bits & (1u64 << 63) != 0 {
            u64::MAX
        } else {
            1u64 << 63
        };
        bits ^ mask
    });
    Ok(out)
}

/// `{"drag_files": {"paths": […], "at": [x, y]}}` (or `"key": …` for the centre of an element's shown part) moves a
/// file drag from another app over the window; `{"drag_files": "leave"}` takes it away.
/// `{"drop_files": {…, "hover": s}}` drags the files there for `s` seconds (default 0), then
/// drops them. Whether `e` was one.
fn parse_files(e: &Value, t: f64, out: &mut Vec<Ev>) -> Result<bool, String> {
    let (spec, drop) = match (e.get("drag_files"), e.get("drop_files")) {
        (Some(spec), _) => (spec, false),
        (None, Some(spec)) => (spec, true),
        (None, None) => return Ok(false),
    };
    if !drop && spec == "leave" {
        out.push(Ev { t, kind: Kind::Files(FileStep::Leave), pos: Pos::Rel(0.0, 0.0) });
        return Ok(true);
    }
    let name = if drop { "drop_files" } else { "drag_files" };
    let paths: Vec<std::path::PathBuf> = spec["paths"].as_array()
        .ok_or_else(|| format!("{name} needs \"paths\": [\"a file\", …]"))?
        .iter()
        .map(|p| p.as_str().map(std::path::PathBuf::from).ok_or_else(|| format!("{name}: paths are strings")))
        .collect::<Result<_, _>>()?;
    let pos = match (spec["at"].as_array(), spec["key"].as_str()) {
        (Some(at), _) if at.len() == 2 && at.iter().all(Value::is_number) =>
            Pos::Xy(at[0].as_f64().unwrap_or(0.0) as f32, at[1].as_f64().unwrap_or(0.0) as f32),
        (None, Some(key)) => Pos::Key(key.to_owned()),
        _ => return Err(format!("{name} needs \"at\": [x, y] or \"key\"")),
    };
    if let (Pos::Key(key), Some(wait_s)) = (&pos, parse_wait_s(e.get("wait_s").or_else(|| spec.get("wait_s")))?) {
        out.push(Ev { t, kind: Kind::AwaitKey { key: key.clone(), wait_s }, pos: Pos::Rel(0.0, 0.0) });
    }
    out.push(Ev { t, kind: Kind::Files(FileStep::Hover(paths.clone())), pos: pos.clone() });
    if drop {
        let hover = script_secs(spec, "hover", 0.0)?;
        out.push(Ev { t: t + hover, kind: Kind::Files(FileStep::Drop(paths)), pos });
    }
    Ok(true)
}

/// `at` plus `secs`, or why a script cannot wait that long: a wait is held to a duration and a
/// deadline the clock can hold, so a parsed finite number such as 1e300 reports instead of
/// panicking in the conversion.
#[doc(hidden)] pub fn wait_until(at: crate::time::Instant, secs: f64) -> Result<crate::time::Instant, String> {
    std::time::Duration::try_from_secs_f64(secs.max(0.0))
        .ok().and_then(|wait| at.checked_add(wait))
        .ok_or_else(|| format!("wait_s {secs} s is beyond what this clock can wait"))
}

/// A script field holding seconds: finite, not negative and no longer than MAX_SCRIPT_SECS,
/// or a message naming the field. A 1e300 would otherwise become an event time no clock can
/// hold and no run can reach.
fn script_secs(v: &Value, key: &str, default: f64) -> Result<f64, String> {
    let secs = v[key].as_f64().unwrap_or(default);
    if !(secs.is_finite() && (0.0..=MAX_SCRIPT_SECS).contains(&secs)) {
        return Err(format!("a script's \"{key}\" must be between 0 and {MAX_SCRIPT_SECS} seconds: {secs}"));
    }
    Ok(secs)
}

fn parse_wait_s(v: Option<&Value>) -> Result<Option<f64>, String> {
    let Some(v) = v.filter(|v| !v.is_null()) else { return Ok(None) };
    let wait_s = v.as_f64().filter(|w| w.is_finite() && (0.0..=MAX_SCRIPT_SECS).contains(w))
        .ok_or_else(|| format!("wait_s must be between 0 and {MAX_SCRIPT_SECS} seconds"))?;
    Ok((wait_s > 0.0).then_some(wait_s))
}
