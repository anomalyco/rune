//! Minimal Rune island registered for hosting inside an existing React page.
//!
//! Build for the browser with:
//! `scripts/web-build.sh web-react-island --out target/web-react-island --no-html`
//! Or open a standalone desktop preview with:
//! `cargo run -p web-react-island`

#![forbid(unsafe_code)]

use rune::rune_json::{self, Value};
use rune::tok::{self, type_};
#[cfg(not(target_arch = "wasm32"))]
use rune::AppSpec;
#[cfg(target_arch = "wasm32")]
use rune::Tx;
use rune::{Cx, El, col, el, row, text};

/// Typed props decoded from the JSON object passed by the React host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CounterProps {
    pub label: String,
    pub count: i64,
}

impl Default for CounterProps {
    fn default() -> Self {
        Self {
            label: "Clicks".into(),
            count: 0,
        }
    }
}

/// Decodes [`CounterProps`] with Rune's built-in `rune-json` parser (no `serde` required).
pub fn parse_props(json: &str) -> Result<CounterProps, String> {
    let value = rune_json::parse_owned(json).map_err(|err| format!("invalid props JSON: {err}"))?;
    if value.as_object().is_none() {
        return Err("counter props must be a JSON object".into());
    }
    let defaults = CounterProps::default();
    let label = value
        .get("label")
        .and_then(Value::as_str)
        .map_or(defaults.label, str::to_owned);
    let count = value
        .get("count")
        .and_then(Value::as_i64)
        .unwrap_or(defaults.count);
    Ok(CounterProps { label, count })
}

struct State {
    props: CounterProps,
    #[cfg(target_arch = "wasm32")]
    host: rune::web::IslandHost,
}

impl State {
    #[cfg(target_arch = "wasm32")]
    fn from_host(host: rune::web::IslandHost, props: CounterProps) -> Self {
        Self { props, host }
    }

    fn emit_change(&self, delta: i64, next: i64) {
        #[cfg(target_arch = "wasm32")]
        {
            let detail = Value::Object(vec![
                ("count".into(), Value::Int(next)),
                ("delta".into(), Value::Int(delta)),
                ("label".into(), Value::String(self.props.label.clone())),
            ]);
            self.host.emit_value("rune-counter-change", &detail).ok();
        }
        #[cfg(not(target_arch = "wasm32"))]
        let _ = (delta, next);
    }
}

#[cfg(target_arch = "wasm32")]
fn apply_props(state: &mut State, props: CounterProps, _tx: &mut Tx) {
    state.props = props;
}

fn step_button(
    key: &'static str,
    caption: &'static str,
    label: &'static str,
    delta: i64,
    dark: bool,
) -> El {
    let t = tok::theme(dark);
    el().key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .px(12.0)
        .py(6.0)
        .radius(8.0)
        .fill(tok::accent(0, dark))
        .on_press(move |state: &mut State| {
            let next = state.props.count.saturating_add(delta);
            state.props.count = next;
            state.emit_change(delta, next);
        })
        .child(text(caption).font(type_::BODY).color(t.text))
}

fn view(state: &State, cx: &mut Cx<State>) -> El {
    let dark = cx.system_dark();
    let t = tok::theme(dark);
    let heading = text(format!("{}: {}", state.props.label, state.props.count))
        .font(type_::TITLE)
        .color(t.text);
    let controls = row()
        .key("controls")
        .gap(8.0)
        .child(step_button("dec", "-", "Decrement", -1, dark))
        .child(step_button("inc", "+", "Increment", 1, dark));
    col()
        .key("root")
        .w_full()
        .h_full()
        .center()
        .gap(12.0)
        .padding(16.0)
        .fill(t.card)
        .child(heading)
        .child(controls)
}

/// Registers the `"counter"` island when the compiled WebAssembly module loads.
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub fn start() -> Result<(), wasm_bindgen::JsValue> {
    rune::web::register_json_island("counter", parse_props, State::from_host, apply_props, view)
        .map_err(|err| wasm_bindgen::JsValue::from_str(&err))
}

/// Opens a standalone desktop preview of the island view for local iteration and snapshots.
#[cfg(not(target_arch = "wasm32"))]
pub fn run_preview() {
    AppSpec::without_init("Counter island", (300.0, 120.0), view)
        .with_state(State {
            props: CounterProps::default(),
        })
        .run();
}

#[cfg(test)]
mod tests {
    use super::{CounterProps, parse_props};

    #[test]
    fn parse_props_reads_fields_and_defaults() {
        assert_eq!(parse_props("{}").unwrap(), CounterProps::default());
        assert_eq!(
            parse_props(r#"{"label":"Unread","count":5}"#).unwrap(),
            CounterProps {
                label: "Unread".into(),
                count: 5,
            }
        );
        assert!(parse_props("[]").is_err());
        assert!(parse_props("{bad").is_err());
    }
}
