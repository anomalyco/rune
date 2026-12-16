//! MCP tool declarations and their `rune-inspect` JSON-RPC method mapping.

use serde_json::{Map, Value, json};

fn rune_input_event_item_schema() -> Value {
    let event_types = [
        "move",
        "down",
        "up",
        "tap",
        "click",
        "double-click",
        "double-tap",
        "triple-click",
        "secondary-down",
        "secondary-up",
        "secondary-click",
        "drag",
        "type",
        "key",
        "key-up",
        "shortcut",
        "wheel",
        "scroll",
        "fling",
        "magnify",
        "rotate",
        "smart-magnify",
        "pointer-motion",
        "clipboard",
        "paste",
        "ime",
        "resize",
        "menu-pick",
        "menu-cancel",
        "file-dialog",
        "file-dialog-cancel",
        "mark",
    ];
    let buttons = ["primary", "secondary", "middle", "back", "forward"];
    let phases = ["began", "moved", "ended"];
    let mut props = Map::new();
    props.insert("t".into(), json!({ "type": "number", "minimum": 0 }));
    props.insert(
        "type".into(),
        json!({ "type": "string", "enum": event_types }),
    );
    for num in ["x", "y", "dx", "dy", "delta", "degrees"] {
        props.insert(num.into(), json!({ "type": "number" }));
    }
    for non_neg in ["dur", "gap", "every"] {
        props.insert(non_neg.into(), json!({ "type": "number", "minimum": 0 }));
    }
    for s in [
        "key",
        "to",
        "text",
        "name",
        "code",
        "chord",
        "mods",
        "shortcut",
        "physical",
        "modifier",
        "focus_key",
        "preedit",
        "commit",
    ] {
        props.insert(s.into(), json!({ "type": "string" }));
    }
    for b in [
        "repeat", "shift", "ctrl", "alt", "cmd", "logo", "precise", "notch", "momentum", "down",
        "focus", "ring",
    ] {
        props.insert(b.into(), json!({ "type": "boolean" }));
    }
    props.insert("button".into(), json!({ "type": "string", "enum": buttons }));
    props.insert("phase".into(), json!({ "type": "string", "enum": phases }));
    props.insert("hold".into(), json!({ "type": ["number", "string"] }));
    props.insert("clipboard".into(), json!({ "type": ["string", "object"] }));
    props.insert("paste".into(), json!({ "type": ["string", "object"] }));
    props.insert("formats".into(), json!({ "type": "object" }));
    props.insert("drag_files".into(), json!({ "type": ["string", "object"] }));
    props.insert("drop_files".into(), json!({ "type": "object" }));
    json!({
        "type": "object",
        "properties": Value::Object(props),
        "additionalProperties": true
    })
}

fn rune_input_tool_decl() -> Value {
    let item_schema = rune_input_event_item_schema();
    json!({
        "name": "rune_input",
        "description": "Inject synthetic pointer, wheel, keyboard, text, clipboard, IME, modifier, or file-drop script events into a window. Use {\"clipboard\": \"...\" | {\"text\", \"html\", \"rtf\", \"formats\": {\"<mime>\": \"<utf8>\" | [<u8>] | {\"text\"|\"bytes\"}}}} (or {\"type\": \"clipboard\", ...}) to seed an isolated in-memory clipboard for app-driven reads (Tx::read_clipboard, Tx::clipboard_formats, Tx::read_clipboard_format), and optional \"formats\" on \"paste\" events for custom MIME payloads. When multiple events in \"events\" carry distinct increasing \"t\" timestamps and awaitFrame is true, each timestamp step is dispatched across its own presented frame.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "window": {
                    "type": "string",
                    "description": "Target window key (defaults to primary window)."
                },
                "events": {
                    "type": "array",
                    "description": "Ordered array of Rune script event objects (up to 4096 expanded events). Supports pointer (move, down, up, tap, click, double-click, triple-click, secondary-down, secondary-up, secondary-click, drag, wheel, scroll, fling, magnify, rotate, smart-magnify, pointer-motion), keyboard/text/clipboard (type, key, key-up, shortcut, clipboard, paste with optional \"formats\", ime), and shorthand keys (shortcut, physical, modifier, hold, clipboard, paste, focus, focus_key, drag_files, drop_files, prefer, text_scale). Optional \"t\" (seconds) paces multi-step gestures across frames.",
                    "items": item_schema
                },
                "event": {
                    "type": "object",
                    "description": "Single script event object (alternative to \"events\")."
                },
                "awaitFrame": {
                    "type": "boolean",
                    "description": "Wait until the next presented frame after dispatching (default: true)."
                },
                "timeout": {
                    "type": "number",
                    "minimum": 0,
                    "maximum": 300,
                    "description": "Frame-wait timeout in seconds (0..=300, default: 10)."
                }
            }
        }
    })
}

/// Supported MCP tool declarations forwarding to the local `rune-inspect` v2 socket.
pub fn mcp_tool_catalog() -> Value {
    let input_tool = rune_input_tool_decl();
    json!({
        "tools": [
            {
                "name": "rune_windows",
                "description": "List open windows with their frame count and semantic tree revision.",
                "inputSchema": { "type": "object", "properties": {} }
            },
            {
                "name": "rune_tree",
                "description": "Inspect a window's full element tree and record its semantic revision.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "window": { "type": "string" } }
                }
            },
            {
                "name": "rune_tree_diff",
                "description": "Return a privacy-safe incremental semantic tree delta from sinceRevision.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "window": { "type": "string" },
                        "sinceRevision": { "type": "integer", "minimum": 0 },
                        "allowKeys": { "type": "array", "items": { "type": "string" } }
                    }
                }
            },
            {
                "name": "rune_action",
                "description": "Dispatch a revision-fenced semantic accessibility action; rejects stale revisions.",
                "inputSchema": {
                    "type": "object",
                    "required": ["revision", "action"],
                    "properties": {
                        "window": { "type": "string" },
                        "revision": { "type": "integer", "minimum": 0 },
                        "nodeId": { "type": "integer", "minimum": 1 },
                        "key": { "type": "string" },
                        "action": { "type": "string" },
                        "customId": { "type": "string" },
                        "awaitFrame": { "type": "boolean" },
                        "timeout": { "type": "number" }
                    }
                }
            },
            input_tool,
            {
                "name": "rune_capture_save",
                "description": "Save a bounded, privacy-safe observed diagnostic .runecap bundle off the UI thread.",
                "inputSchema": {
                    "type": "object",
                    "required": ["path"],
                    "properties": {
                        "window": { "type": "string" },
                        "path": { "type": "string" },
                        "maxBytes": { "type": "integer" },
                        "buildId": { "type": "string" },
                        "allowKeys": { "type": "array", "items": { "type": "string" } }
                    }
                }
            },
            {
                "name": "rune_snap",
                "description": "Capture a window PNG screenshot off the UI thread.",
                "inputSchema": {
                    "type": "object",
                    "required": ["path"],
                    "properties": {
                        "window": { "type": "string" },
                        "path": { "type": "string" },
                        "rect": { "type": "array", "items": { "type": "number" }, "minItems": 4, "maxItems": 4 }
                    }
                }
            },
            {
                "name": "rune_wait",
                "description": "Wait for a deterministic element/text/idle/frame condition.",
                "inputSchema": { "type": "object" }
            },
            {
                "name": "rune_clock",
                "description": "Switch or advance a window's virtual frame clock.",
                "inputSchema": { "type": "object" }
            },
            {
                "name": "rune_a11y_audit",
                "description": "Audit a window's accessibility tree for WCAG 2.2 AA structural issues and optional text contrast.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "window": { "type": "string" },
                        "contrast": { "type": "boolean" },
                        "minTargetSize": { "type": "number" },
                        "disable": { "type": "array", "items": { "type": "string" } },
                        "enable": { "type": "array", "items": { "type": "string" } },
                        "allowKeys": { "type": "array", "items": { "type": "string" } }
                    }
                }
            }
        ]
    })
}

/// Maps an MCP tool name to the corresponding `rune-inspect` JSON-RPC method name.
pub fn map_mcp_tool_to_method(tool: &str) -> Option<&'static str> {
    match tool {
        "rune_windows" => Some("windows"),
        "rune_tree" => Some("tree"),
        "rune_tree_diff" => Some("tree.diff"),
        "rune_a11y_audit" => Some("a11y.audit"),
        "rune_action" => Some("action"),
        "rune_input" => Some("input"),
        "rune_capture_save" => Some("capture.save"),
        "rune_snap" => Some("snap"),
        "rune_wait" => Some("wait"),
        "rune_clock" => Some("clock"),
        _ => None,
    }
}
