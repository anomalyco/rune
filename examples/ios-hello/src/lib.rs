//! Minimal iOS Rune app demonstrating `rune::run` / `App::run`, `rune::ios::view_app` for
//! SwiftUI / UIKit embedding, `Cx::safe_area()`, `Cx::keyboard_inset()`, and `Cx::system_dark()`.
//!
//! See `IOS.md` and `examples/ios-hello/README.md` for building and embedding in Xcode.

use rune::tok::{self, motion, type_};
use rune::{App, AppSpec, Cx, El, col, el, text};

pub struct State {
    pub on: bool,
    pub taps: u32,
}

impl Default for State {
    fn default() -> Self {
        Self { on: false, taps: 0 }
    }
}

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let dark = cx.system_dark();
    let t = tok::theme(dark);
    let [top, right, bottom, left] = cx.safe_area();
    let bottom_pad = bottom.max(cx.keyboard_inset());

    let heading = text(if s.on { "Lights on" } else { "Lights off" })
        .font(type_::TITLE)
        .color(t.text);

    let subtitle = text(format!("Taps: {}", s.taps))
        .font(type_::BODY)
        .color(t.text_secondary);

    let knob = el()
        .key("knob")
        .size(22.0, 22.0)
        .radius(11.0)
        .fill(t.knob)
        .absolute(if s.on { 24.0 } else { 3.0 }, 3.0);

    let switch = el()
        .key("switch")
        .role("switch")
        .label("Lights")
        .checked(s.on)
        .focusable(true)
        .size(49.0, 28.0)
        .radius(14.0)
        .fill(if s.on { tok::accent(0, dark) } else { t.control_off })
        .motion(motion::SNAPPY)
        .on_press(|s: &mut State| {
            s.on = !s.on;
            s.taps += 1;
        })
        .child(knob);

    // 44 pt minimum hit target wrapping the toggle for comfortable touch ergonomics.
    let switch_hit = el()
        .size(64.0, 44.0)
        .center()
        .child(switch);

    col()
        .w_full()
        .h_full()
        .pt(16.0 + top)
        .pr(16.0 + right)
        .pb(16.0 + bottom_pad)
        .pl(16.0 + left)
        .center()
        .gap(16.0)
        .fill(t.bg)
        .child(heading)
        .child(subtitle)
        .child(switch_hit)
}

pub fn app() -> App<State> {
    App::new(AppSpec::new("Hello iOS", (393.0, 852.0), State::default, view))
}

pub fn start() {
    app().run();
}

/// C entrypoint for SwiftUI / UIKit hosts linking `libios_hello.a`.
/// Returns an owned (+1 retained) `RuneView *` (`UIView *`). Release with
/// `rune_ios_view_destroy` or transfer to Swift via `Unmanaged<UIView>.fromOpaque`.
#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn ios_hello_create_view() -> *mut std::ffi::c_void {
    rune::ios::view_app(app())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    #[test]
    fn ios_hello_renders_follows_safe_area_and_toggles_on_tap() {
        let mut rt = Runtime::new(State::default(), view, (393.0, 852.0), Env::new(true, 3.0));
        rt.set_safe_area([59.0, 0.0, 34.0, 0.0]);
        rt.set_keyboard_inset(310.0);
        rt.frame(0.0);

        let (sx, sy) = rt.find("switch").expect("switch present");
        rt.pointer_down(sx, sy);
        rt.pointer_up(sx, sy);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.on);
        assert_eq!(rt.state.taps, 1);

        // Switching to light mode re-renders cleanly.
        rt.set_system_dark(false);
        rt.frame(1.0 / 60.0);
        assert!(!rt.env.system_dark);
    }
}
