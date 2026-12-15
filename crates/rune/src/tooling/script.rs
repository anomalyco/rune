//! Parsing a `--script`'s JSON into input events.
//!
//! Key input rules:
//! - `"type"` steps send character key events to the currently focused element and ignore `"key"`
//!   as a typing target; focus the element first with `"tap"` or `"focus_key"`.
//! - `"key"` and `"key-up"` steps use `"cmd": true` for cross-platform primary shortcuts
//!   (Command on macOS/iOS, Control on Linux/Windows) and `"ctrl": true` for physical Control only.

use super::*;

/// `{"text": …, "html": …, "rtf": …, "png": "path/to/image.png"}`, each optional, as another
/// app's clipboard would hold. When `allow_file_io` is false (used by `--inspect-socket` parsing),
/// `png` file paths are refused without touching the filesystem.
fn paste_content(e: &Value, allow_file_io: bool) -> Result<crate::ClipboardContent, String> {
    let mut content = crate::ClipboardContent::new(e["text"].as_str().unwrap_or(""));
    if let Some(html) = e["html"].as_str() { content = content.with_html(html); }
    if let Some(rtf) = e["rtf"].as_str() { content = content.with_rtf(rtf); }
    if let Some(png_val) = e.get("png") && !png_val.is_null() {
        if !allow_file_io {
            return Err("paste \"png\" file paths are not allowed during --inspect-socket input parsing".into());
        }
        let Some(path) = png_val.as_str() else {
            return Err("paste \"png\" must be a file path string".into());
        };
        let bytes = read_bounded_paste_png(path)?;
        let image = crate::ClipboardImage::from_png(bytes)
            .ok_or_else(|| format!("paste png {path}: not a PNG, or over clipboard::MAX_IMAGE_BYTES"))?;
        content = content.with_image(image);
    }
    Ok(content)
}

fn read_bounded_paste_png(path: &str) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let max = crate::clipboard::MAX_IMAGE_BYTES;
    let file = std::fs::File::open(path).map_err(|err| format!("paste png {path}: {err}"))?;
    let mut buf = Vec::new();
    file.take((max as u64).saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|err| format!("paste png {path}: {err}"))?;
    if buf.len() > max {
        return Err(format!("paste png {path}: over clipboard::MAX_IMAGE_BYTES ({max} bytes)"));
    }
    Ok(buf)
}

/// The longest moment a script may name: a day. A finite `1e300` would otherwise reach a
/// `Duration::from_secs_f64` or ask for an unbounded run.
pub(crate) const MAX_SCRIPT_SECS: f64 = 86_400.0;

#[cfg(test)]
pub(crate) fn parse_script(list: Value) -> Vec<Ev> {
    try_parse_script(list).unwrap_or_else(|e| panic!("invalid test script: {e}"))
}

pub(crate) fn try_parse_script(list: Value) -> Result<Vec<Ev>, String> {
    try_parse_script_bounded(list, None, true)
}

/// Parses a script event array while charging every gesture/text expansion against `max_events`
/// BEFORE allocating, and optionally forbidding filesystem reads (`allow_file_io == false`).
pub(crate) fn try_parse_script_bounded(
    list: Value,
    max_events: Option<usize>,
    allow_file_io: bool,
) -> Result<Vec<Ev>, String> {
    let Value::Array(items) = list else {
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
                obj.keys().all(|k| k == "t" || k == "window" || (k == "type" && obj[k] == "window"))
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
                "sleep" | "will-sleep" | "will_sleep" => crate::PowerEvent::WillSleep,
                "wake" | "did-wake" | "did_wake" => crate::PowerEvent::DidWake {
                    user: e["user"].as_bool().unwrap_or(true),
                },
                "dark-wake" | "dark_wake" => crate::PowerEvent::DidWake { user: false },
                "lock" | "screen-locked" | "screen_locked" => crate::PowerEvent::ScreenLocked,
                "unlock" | "screen-unlocked" | "screen_unlocked" => crate::PowerEvent::ScreenUnlocked,
                "session-active" | "session_active" => crate::PowerEvent::SessionActive,
                "session-inactive" | "session_inactive" => crate::PowerEvent::SessionInactive,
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
                for key in obj.keys() {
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
            let chord: crate::Shortcut = chord.parse().map_err(|e: crate::ShortcutError| e.to_string())?;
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
            use crate::PhysicalKeyCode as Code;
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
            let shortcut = shortcut.parse().map_err(|e: crate::ShortcutError| e.to_string())?;
            out.push(Ev { t, kind: Kind::Shortcut(shortcut), pos: Pos::Rel(0.0, 0.0) });
            continue;
        }
        if !e["paste"].is_null() {
            eased_input::check_event_budget(out.len(), 1, max_events)?;
            let paste = if e["paste"].is_string() { serde_json::json!({ "text": e["paste"] }) } else { e["paste"].clone() };
            out.push(Ev { t, kind: Kind::Paste(paste_content(&paste, allow_file_io)?), pos: Pos::Rel(0.0, 0.0) });
            continue;
        }
        if parse_files(&e, t, &mut out)? { continue; }
        if e["type"] == "shortcut" {
            let chord = e["chord"].as_str()
                .ok_or_else(|| "a \"shortcut\" event needs a \"chord\", like \"cmd+space\"".to_owned())?;
            let chord = chord.parse().map_err(|e: crate::ShortcutError| e.to_string())?;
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
        if let (Pos::Key(key), Some(wait_s)) = (&pos, parse_wait_s(e.get("wait_s"))?) {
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
        let (down, up) = match button {
            crate::PointerButton::Primary => (Kind::Down, Kind::Up),
            crate::PointerButton::Secondary => (Kind::SecondaryDown, Kind::SecondaryUp),
            b => (Kind::ButtonDown(b), Kind::ButtonUp(b)),
        };
        // A gesture at an element or point moves the pointer there first.
        let gesture_at = |out: &mut Vec<Ev>, pos: &Pos| if !matches!(pos, Pos::Rel(..)) { out.push(Ev { t, kind: Kind::Move, pos: pos.clone() }) };
        match ty {
            "move" => out.push(Ev { t, kind: Kind::Move, pos }),
            "down" => {
                out.push(Ev { t, kind: Kind::Move, pos: pos.clone() });
                out.push(Ev { t, kind: down, pos });
            }
            "up" => out.push(Ev { t, kind: up, pos }),
            "secondary-down" => out.push(Ev { t, kind: Kind::SecondaryDown, pos }),
            "secondary-up" => out.push(Ev { t, kind: Kind::SecondaryUp, pos }),
            "secondary-click" => {
                out.push(Ev { t, kind: Kind::SecondaryDown, pos: pos.clone() });
                out.push(Ev { t: t + script_secs(&e, "hold", 0.08)?, kind: Kind::SecondaryUp, pos });
            }
            "tap" | "click" => {
                out.push(Ev { t, kind: Kind::Move, pos: pos.clone() });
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
                out.push(Ev { t, kind: Kind::Move, pos: pos.clone() });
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
                        kind: Kind::Move,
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
                        None => code.parse::<crate::Shortcut>().map_err(|e| e.to_string())?.physical_key(),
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
                    None | Some(Value::Null) => false,
                    Some(v) => v.as_bool().ok_or_else(|| "wheel \"momentum\" must be a boolean".to_owned())?,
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
                let ev = crate::WheelEvent::new(d("dx"), d("dy"))
                    .mods(script_mods(&e))
                    .phase(phase)
                    .momentum(momentum)
                    .precise(e["precise"].as_bool().unwrap_or(true))
                    .notch(e["notch"].as_bool().unwrap_or(false))
                    .time(time);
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
                    (Some(p), None, Some(checked)) => Kind::FileDialogChoice(crate::FileDialogChoice::new(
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
                            Some(checked) => Kind::FileDialogChoice(crate::FileDialogChoice::new(paths, None, checked)),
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
    out.sort_by(|a, b| a.t.total_cmp(&b.t));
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
pub(super) fn wait_until(at: crate::time::Instant, secs: f64) -> Result<crate::time::Instant, String> {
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

fn parse_service(spec: &Value) -> Result<(String, crate::ServiceInput), String> {
    let obj = spec.as_object().ok_or_else(|| "service must be a JSON object with \"message\"".to_owned())?;
    let message = obj.get("message").and_then(Value::as_str).filter(|s| !s.is_empty())
        .ok_or_else(|| "service needs a non-empty \"message\" string".to_owned())?.to_owned();
    let opt_str = |key: &str| -> Result<Option<String>, String> {
        match obj.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.clone())),
            Some(_) => Err(["service.", key, " must be a string"].concat()),
        }
    };
    let opt_str_vec = |key: &str| -> Result<Vec<String>, String> {
        match obj.get(key) {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(Value::Array(arr)) => arr.iter()
                .map(|v| v.as_str().map(str::to_owned).ok_or_else(|| ["service.", key, " entries must be strings"].concat()))
                .collect(),
            Some(_) => Err(["service.", key, " must be an array of strings"].concat()),
        }
    };
    let image = match obj.get("image") {
        None | Some(Value::Null) => None,
        Some(Value::Array(arr)) => Some(arr.iter().map(|v| {
            v.as_u64().and_then(|n| u8::try_from(n).ok())
                .ok_or_else(|| "service.image entries must be byte integers 0..=255".to_owned())
        }).collect::<Result<Vec<u8>, _>>()?),
        Some(_) => return Err("service.image must be an array of byte integers".to_owned()),
    };
    let input = crate::ServiceInput {
        text: opt_str("text")?,
        urls: opt_str_vec("urls")?,
        files: opt_str_vec("files")?.into_iter().map(std::path::PathBuf::from).collect(),
        image,
        user_data: opt_str("user_data")?,
    };
    Ok((message, input))
}

fn parse_share(spec: &Value) -> Result<crate::SharedContent, String> {
    if let Some(text) = spec.as_str() {
        if text.is_empty() {
            return Err("share text string must be non-empty".to_owned());
        }
        return Ok(crate::SharedContent::new().with_text(text));
    }
    let obj = spec
        .as_object()
        .ok_or_else(|| "share must be a non-empty string or a JSON object".to_owned())?;
    for key in obj.keys() {
        if !matches!(key.as_str(), "text" | "subject" | "html" | "mime" | "files") {
            return Err(format!("unknown share key {key:?}; expected text, subject, html, mime, or files"));
        }
    }
    let opt_str = |key: &str| -> Result<Option<String>, String> {
        match obj.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok((!s.is_empty()).then(|| s.clone())),
            Some(_) => Err(["share.", key, " must be a string"].concat()),
        }
    };
    let mut files = Vec::new();
    match obj.get("files") {
        None | Some(Value::Null) => {}
        Some(Value::Array(arr)) => {
            for entry in arr {
                if let Some(path) = entry.as_str() {
                    if path.is_empty() {
                        return Err("share.files path entries must be non-empty strings".to_owned());
                    }
                    files.push(crate::FileHandle::from_path(path));
                } else if let Some(file_obj) = entry.as_object() {
                    for fkey in file_obj.keys() {
                        if !matches!(fkey.as_str(), "name" | "bytes" | "text" | "mime") {
                            return Err(format!("unknown share.files entry key {fkey:?}"));
                        }
                    }
                    let name = file_obj
                        .get("name")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| "share.files object entries need a non-empty \"name\" string".to_owned())?;
                    let bytes = match (file_obj.get("bytes"), file_obj.get("text")) {
                        (Some(_), Some(_)) => {
                            return Err("share.files object entry cannot set both \"bytes\" and \"text\"".to_owned());
                        }
                        (Some(Value::Array(raw)), None) => raw
                            .iter()
                            .map(|v| {
                                v.as_u64()
                                    .and_then(|n| u8::try_from(n).ok())
                                    .ok_or_else(|| "share.files.bytes entries must be byte integers 0..=255".to_owned())
                            })
                            .collect::<Result<Vec<u8>, _>>()?,
                        (Some(_), None) => return Err("share.files.bytes must be an array of byte integers".to_owned()),
                        (None, Some(Value::String(s))) => s.as_bytes().to_vec(),
                        (None, Some(_)) => return Err("share.files.text must be a string".to_owned()),
                        (None, None) => Vec::new(),
                    };
                    let mut handle = crate::FileHandle::from_bytes(name, bytes);
                    match file_obj.get("mime") {
                        None | Some(Value::Null) => {}
                        Some(Value::String(mime)) => {
                            if !mime.is_empty() {
                                handle = handle.with_mime(mime.as_str());
                            }
                        }
                        Some(_) => return Err("share.files.mime must be a string".to_owned()),
                    }
                    files.push(handle);
                } else {
                    return Err("share.files entries must be path strings or {name, bytes|text, mime?} objects".to_owned());
                }
            }
        }
        Some(_) => return Err("share.files must be an array".to_owned()),
    }
    let mut content = crate::SharedContent::new();
    if let Some(text) = opt_str("text")? { content = content.with_text(text); }
    if let Some(subject) = opt_str("subject")? { content = content.with_subject(subject); }
    if let Some(html) = opt_str("html")? { content = content.with_html(html); }
    if let Some(mime) = opt_str("mime")? { content = content.with_mime(mime); }
    content = content.with_files(files);
    if content.is_empty() {
        return Err("share must include at least one of text, subject, html, or files".to_owned());
    }
    Ok(content)
}

pub(crate) fn parse_prefer_event(spec: &Value) -> Result<PreferPrefs, String> {
    let obj = spec.as_object().ok_or_else(|| {
        "prefer must be a JSON object with boolean keys reduce_motion, reduce_transparency, or increase_contrast".to_owned()
    })?;
    let mut prefs = PreferPrefs::default();
    for (key, value) in obj {
        let slot = match key.as_str() {
            "reduce_motion" => &mut prefs.reduce_motion,
            "reduce_transparency" => &mut prefs.reduce_transparency,
            "increase_contrast" => &mut prefs.increase_contrast,
            other => return Err(format!(
                "unknown prefer key {other:?}; expected reduce_motion, reduce_transparency, or increase_contrast"
            )),
        };
        *slot = Some(value.as_bool().ok_or_else(|| ["prefer.", key.as_str(), " must be a boolean"].concat())?);
    }
    Ok(prefs)
}

pub(crate) fn parse_text_scale_event(spec: &Value) -> Result<f32, String> {
    let raw = spec.as_f64().ok_or_else(|| "text_scale must be a finite number above 0".to_owned())?;
    if !raw.is_finite() || raw <= 0.0 {
        return Err(format!("text_scale must be a finite number above 0: {raw}"));
    }
    crate::platform::text_scale::sanitize(raw as f32)
        .ok_or_else(|| format!("text_scale must be a finite number above 0: {raw}"))
}

fn parse_wait_s(v: Option<&Value>) -> Result<Option<f64>, String> {
    let Some(v) = v.filter(|v| !v.is_null()) else { return Ok(None) };
    let wait_s = v.as_f64().filter(|w| w.is_finite() && (0.0..=MAX_SCRIPT_SECS).contains(w))
        .ok_or_else(|| format!("wait_s must be between 0 and {MAX_SCRIPT_SECS} seconds"))?;
    Ok((wait_s > 0.0).then_some(wait_s))
}
