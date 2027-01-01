#!/usr/bin/env bun
// Offline Wayland XML -> Rust protocol bindings generator for `crates/rune-wayland/src/proto/`.
//
// Zero npm dependencies (runs under both Bun and Node.js).
//
// Regenerate `rune-wayland`'s built-in protocols:
//   bun tools/gen-wayland-protocols.mjs [--out <dir>] <xml-root-dir-or-cargo-registry-src>...
//
// Generate bindings for a crate outside `rune-wayland`:
//   node tools/gen-wayland-protocols.mjs --external --out <file.rs> \
//     [--crate-path <path>] [--import <mod-path>]... <protocol.xml>...
//
// Each built-in generated Rust file stays strictly under 800 lines with single-word filenames to
// satisfy `scripts/file-size.sh` and `scripts/folder-shape.sh`.

import { readdirSync, readFileSync, statSync, writeFileSync, mkdirSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

const KEYWORDS = new Set([
  "abstract", "alignof", "as", "become", "box", "break", "const", "continue", "crate", "do",
  "else", "enum", "extern", "false", "final", "fn", "for", "if", "impl", "in", "let", "loop",
  "macro", "match", "mod", "move", "mut", "offsetof", "override", "priv", "proc", "pub", "pure",
  "ref", "return", "Self", "self", "sizeof", "static", "struct", "super", "trait", "true", "type",
  "typeof", "unsafe", "unsized", "use", "virtual", "where", "while", "yield", "__handler",
  "__object", "__wl_object_id",
]);

const SKIP_CORE = new Set(["wl_shell", "wl_shell_surface"]);
// Extended interfaces referenced by a `wayland-core` interface: under `wayland-core` alone they
// fall back to a dummy C `wl_interface` stub and gate the referencing request behind `wayland`.
const EXTENDED_STUBS = new Map([["zwp_tablet_tool_v2", "DUMMY_ZWP_TABLET_TOOL_V2_INTERFACE"]]);

// Grouped so every file stays well below 800 LOC and has no underscore prefix family.
const BUCKETS = {
  core: ["wl_display", "wl_registry", "wl_callback", "wl_compositor", "wl_shm_pool", "wl_shm", "wl_buffer", "wl_region", "wl_fixes"],
  surface: ["wl_surface", "wl_subcompositor", "wl_subsurface", "wl_output"],
  input: ["wl_seat", "wl_pointer", "wl_keyboard", "wl_touch"],
  transfer: ["wl_data_offer", "wl_data_source", "wl_data_device", "wl_data_device_manager"],
  shell: ["xdg_wm_base", "xdg_positioner", "xdg_surface", "xdg_toplevel", "xdg_popup"],
  desktop: [
    "xdg_activation_v1", "xdg_activation_token_v1",
    "xdg_wm_dialog_v1", "xdg_dialog_v1",
    "xdg_toplevel_icon_manager_v1", "xdg_toplevel_icon_v1",
    "zxdg_decoration_manager_v1", "zxdg_toplevel_decoration_v1",
    "zxdg_exporter_v2", "zxdg_importer_v2", "zxdg_exported_v2", "zxdg_imported_v2",
    "zxdg_output_manager_v1", "zxdg_output_v1",
  ],
  present: [
    "wp_viewporter", "wp_viewport",
    "wp_presentation", "wp_presentation_feedback",
    "wp_fractional_scale_manager_v1", "wp_fractional_scale_v1",
    "wp_single_pixel_buffer_manager_v1",
    "zwp_idle_inhibit_manager_v1", "zwp_idle_inhibitor_v1",
    "zwp_keyboard_shortcuts_inhibit_manager_v1", "zwp_keyboard_shortcuts_inhibitor_v1",
  ],
  dmabuf: ["zwp_linux_dmabuf_v1", "zwp_linux_buffer_params_v1", "zwp_linux_dmabuf_feedback_v1"],
  color: [
    "wp_color_manager_v1", "wp_color_management_output_v1",
    "wp_color_management_surface_v1", "wp_color_management_surface_feedback_v1",
    "wp_image_description_creator_icc_v1", "wp_image_description_creator_params_v1",
    "wp_image_description_v1", "wp_image_description_info_v1",
  ],
  cursor: ["wp_cursor_shape_manager_v1", "wp_cursor_shape_device_v1"],
  pointer: [
    "wp_pointer_warp_v1",
    "zwp_pointer_constraints_v1", "zwp_locked_pointer_v1", "zwp_confined_pointer_v1",
    "zwp_pointer_gestures_v1", "zwp_pointer_gesture_swipe_v1", "zwp_pointer_gesture_pinch_v1", "zwp_pointer_gesture_hold_v1",
    "zwp_relative_pointer_manager_v1", "zwp_relative_pointer_v1",
  ],
  tablet: [
    "zwp_tablet_manager_v2", "zwp_tablet_seat_v2", "zwp_tablet_tool_v2", "zwp_tablet_v2",
    "zwp_tablet_pad_ring_v2", "zwp_tablet_pad_strip_v2", "zwp_tablet_pad_group_v2",
    "zwp_tablet_pad_v2", "zwp_tablet_pad_dial_v2",
  ],
  text: [
    "zwp_text_input_v3", "zwp_text_input_manager_v3",
    "zwp_primary_selection_device_manager_v1", "zwp_primary_selection_device_v1",
    "zwp_primary_selection_offer_v1", "zwp_primary_selection_source_v1",
  ],
  ext: [
    "ext_background_effect_manager_v1", "ext_background_effect_surface_v1",
    "ext_data_control_manager_v1", "ext_data_control_device_v1",
    "ext_data_control_source_v1", "ext_data_control_offer_v1",
    "ext_session_lock_manager_v1", "ext_session_lock_v1", "ext_session_lock_surface_v1",
  ],
  wlr: [
    "zwlr_layer_shell_v1", "zwlr_layer_surface_v1",
    "zwlr_data_control_manager_v1", "zwlr_data_control_device_v1",
    "zwlr_data_control_source_v1", "zwlr_data_control_offer_v1",
    "zwlr_virtual_pointer_v1", "zwlr_virtual_pointer_manager_v1",
  ],
  plasma: [
    "org_kde_kwin_appmenu_manager", "org_kde_kwin_appmenu",
    "org_kde_kwin_blur_manager", "org_kde_kwin_blur",
  ],
};

// 8 core desktop protocols (38 interfaces) enabled by `rune-wayland`'s `wayland-core` feature.
// The remaining 24 protocols (72 interfaces) in `TARGET_XMLS` are gated behind `wayland`.
const CORE_PROTOCOLS = new Set([
  "wayland.xml",
  "xdg-shell.xml",
  "xdg-activation-v1.xml",
  "xdg-decoration-unstable-v1.xml",
  "xdg-output-unstable-v1.xml",
  "viewporter.xml",
  "cursor-shape-v1.xml",
  "fractional-scale-v1.xml",
]);
const EXTENDED_CFG = '#[cfg(feature = "wayland")]';
const KDE_BLUR_INTERFACES = new Set(["org_kde_kwin_blur_manager", "org_kde_kwin_blur"]);
const KDE_BLUR_CFG = '#[cfg(feature = "kde-blur")]';

const TARGET_XMLS = [
  "wayland.xml",
  "xdg-shell.xml",
  "viewporter.xml",
  "presentation-time.xml",
  "linux-dmabuf-v1.xml",
  "xdg-activation-v1.xml",
  "xdg-dialog-v1.xml",
  "xdg-toplevel-icon-v1.xml",
  "color-management-v1.xml",
  "cursor-shape-v1.xml",
  "fractional-scale-v1.xml",
  "pointer-warp-v1.xml",
  "single-pixel-buffer-v1.xml",
  "ext-background-effect-v1.xml",
  "ext-data-control-v1.xml",
  "ext-session-lock-v1.xml",
  "xdg-decoration-unstable-v1.xml",
  "xdg-foreign-unstable-v2.xml",
  "xdg-output-unstable-v1.xml",
  "idle-inhibit-unstable-v1.xml",
  "keyboard-shortcuts-inhibit-unstable-v1.xml",
  "pointer-constraints-unstable-v1.xml",
  "pointer-gestures-unstable-v1.xml",
  "primary-selection-unstable-v1.xml",
  "relative-pointer-unstable-v1.xml",
  "tablet-v2.xml",
  "text-input-unstable-v3.xml",
  "wlr-layer-shell-unstable-v1.xml",
  "wlr-data-control-unstable-v1.xml",
  "wlr-virtual-pointer-unstable-v1.xml",
  "appmenu.xml",
  "blur.xml",
];

function ident(s) {
  return KEYWORDS.has(s) ? `_${s}` : s;
}

function camel(s) {
  const out = s
    .split("_")
    .map((p) => (p ? p[0].toUpperCase() + p.slice(1) : ""))
    .join("");
  return out === "Self" ? "_Self" : out;
}

function entryIdent(s) {
  const c = camel(s);
  return /^[0-9]/.test(s) ? `_${c}` : c;
}

function upper(s) {
  return s.toUpperCase();
}

function parseXml(src) {
  const clean = src.replace(/<!--[\s\S]*?-->/g, "").replace(/<\?[\s\S]*?\?>/g, "");
  const root = { tag: "#root", attrs: {}, children: [] };
  const stack = [root];
  const tagRe = /<(\/)?([a-zA-Z0-9_:-]+)((?:\s+[^<>]*?)?)(\/)?>/g;
  let m;
  while ((m = tagRe.exec(clean))) {
    const [, closing, tag, attrStr, selfClosing] = m;
    if (closing) {
      while (stack.length > 1 && stack[stack.length - 1].tag !== tag) stack.pop();
      if (stack.length > 1) stack.pop();
    } else {
      const attrs = {};
      const aRe = /([a-zA-Z0-9_:-]+)\s*=\s*(?:"([^"]*)"|'([^']*)')/g;
      let am;
      while ((am = aRe.exec(attrStr))) attrs[am[1]] = am[2] ?? am[3];
      const node = { tag, attrs, children: [] };
      stack[stack.length - 1].children.push(node);
      if (!selfClosing) stack.push(node);
    }
  }
  return root.children[0];
}

function walkXmls(dir, out) {
  for (const ent of readdirSync(dir, { withFileTypes: true })) {
    const p = join(dir, ent.name);
    if (ent.isDirectory()) walkXmls(p, out);
    else if (ent.isFile() && ent.name.endsWith(".xml") && !out.has(ent.name)) out.set(ent.name, p);
  }
}

function cSig(msg) {
  let s = msg.since > 1 ? String(msg.since) : "";
  for (const a of msg.args) {
    if (a.allowNull && (a.type === "string" || a.type === "object" || a.type === "array")) s += "?";
    switch (a.type) {
      case "int": s += "i"; break;
      case "uint": s += "u"; break;
      case "fixed": s += "f"; break;
      case "string": s += "s"; break;
      case "object": s += "o"; break;
      case "array": s += "a"; break;
      case "fd": s += "h"; break;
      case "new_id": s += a.interface ? "n" : "sun"; break;
      default: throw new Error(`unknown arg type ${a.type}`);
    }
  }
  return s;
}

const EMPTY_STUBS = new Map();

function cIfacePtr(name, stubs = EMPTY_STUBS) {
  if (!name) return "ptr::null()";
  if (stubs.has(name)) return `&ffi::${stubs.get(name)}`;
  return `&all::${name}::${upper(name)}_C_INTERFACE`;
}

function enumRustType(en) {
  if (en.includes(".")) {
    const [m, n] = en.split(".");
    return `all::${m}::${camel(n)}`;
  }
  return camel(en);
}

function emitInterface(iface, { external = false, stubs = EMPTY_STUBS } = {}) {
  const U = upper(iface.name);
  const T = camel(iface.name);
  const lines = [];
  lines.push(`pub mod ${iface.name} {`);
  lines.push(`    use super::*;`);

  // Opcode / since constants (compact).
  const consts = [];
  iface.requests.forEach((r, idx) => {
    consts.push(`pub const REQ_${upper(r.name)}_OPCODE: u16 = ${idx};`);
    consts.push(`pub const REQ_${upper(r.name)}_SINCE: u32 = ${r.since};`);
  });
  iface.events.forEach((e, idx) => {
    consts.push(`pub const EVT_${upper(e.name)}_OPCODE: u16 = ${idx};`);
    consts.push(`pub const EVT_${upper(e.name)}_SINCE: u32 = ${e.since};`);
  });
  for (let i = 0; i < consts.length; i += 2) {
    lines.push(`    ${consts.slice(i, i + 2).join(" ")}`);
  }

  // Enums & bitfields (4 entries per line to stay compact and readable).
  for (const en of iface.enums) {
    const mac = en.bitfield ? "wl_bits" : "wl_enum";
    const items = en.entries.map((e) => `${entryIdent(e.name)} = 0x${e.value.toString(16)}`);
    if (items.length <= 4) {
      lines.push(`    ${mac}!(${camel(en.name)} { ${items.join(", ")} });`);
    } else {
      lines.push(`    ${mac}!(${camel(en.name)} {`);
      for (let i = 0; i < items.length; i += 4) {
        lines.push(`        ${items.slice(i, i + 4).join(", ")},`);
      }
      lines.push(`    });`);
    }
  }

  // C message tables + Rust MessageDesc arrays.
  function emitMsgTable(msgs, kind) {
    if (msgs.length === 0) return { cPtr: "ptr::null()", descSlice: "&[]" };
    const cRows = [];
    const dRows = [];
    const dRowsFull = [];
    let anyStubbed = false;
    const makeSlots = (m, activeStubs) => {
      const slots = [];
      for (const a of m.args) {
        if (a.type === "new_id" && !a.interface) slots.push("ptr::null()", "ptr::null()", "ptr::null()");
        else if ((a.type === "object" || a.type === "new_id") && a.interface) slots.push(cIfacePtr(a.interface, activeStubs));
        else slots.push("ptr::null()");
      }
      return slots;
    };
    const makeDesc = (m, sigTokens, activeStubs) => {
      const newIdArg = m.args.find((a) => a.type === "new_id");
      const childExpr = newIdArg && newIdArg.interface && !activeStubs.has(newIdArg.interface)
        ? `Some(&all::${newIdArg.interface}::${upper(newIdArg.interface)}_DESC)`
        : "None";
      const objIfaces = m.args
        .filter((a) => a.type === "object" && a.interface && !activeStubs.has(a.interface))
        .map((a) => `&all::${a.interface}::${upper(a.interface)}_DESC`);
      return `MessageDesc { name: "${m.name}", signature: &[${sigTokens.join(", ")}], since: ${m.since}, is_destructor: ${m.isDestructor}, child_interface: ${childExpr}, arg_interfaces: &[${objIfaces.join(", ")}] }`;
    };
    for (const m of msgs) {
      const hasTyped = m.args.some((a) => (a.type === "object" || a.type === "new_id") && a.interface);
      const usesStub = m.args.some((a) => a.interface && stubs.has(a.interface));
      if (usesStub) anyStubbed = true;
      let typesExpr = "ffi::TYPES_NULL.0.as_ptr()";
      if (hasTyped) {
        const tn = `${U}_${upper(kind)}_${upper(m.name)}_TYPES`;
        if (usesStub) {
          const fullSlots = makeSlots(m, EMPTY_STUBS);
          const stubSlots = makeSlots(m, stubs);
          lines.push(`    ${EXTENDED_CFG}`);
          lines.push(`    static ${tn}: SyncSlice<[*const WlInterface; ${fullSlots.length}]> = SyncSlice([${fullSlots.join(", ")}]);`);
          lines.push(`    #[cfg(not(feature = "wayland"))]`);
          lines.push(`    static ${tn}: SyncSlice<[*const WlInterface; ${stubSlots.length}]> = SyncSlice([${stubSlots.join(", ")}]);`);
        } else {
          const slots = makeSlots(m, stubs);
          lines.push(`    static ${tn}: SyncSlice<[*const WlInterface; ${slots.length}]> = SyncSlice([${slots.join(", ")}]);`);
        }
        typesExpr = `${tn}.0.as_ptr()`;
      }
      cRows.push(`WlMessage { name: c"${m.name}".as_ptr(), signature: c"${cSig(m)}".as_ptr(), types: ${typesExpr} }`);

      const sigTokens = m.args.map((a) => {
        switch (a.type) {
          case "int": return "ArgType::Int";
          case "uint": return "ArgType::Uint";
          case "fixed": return "ArgType::Fixed";
          case "string": return `ArgType::Str(${a.allowNull})`;
          case "object": return `ArgType::Object(${a.allowNull})`;
          case "array": return `ArgType::Array(${a.allowNull})`;
          case "fd": return "ArgType::Fd";
          case "new_id": return "ArgType::NewId";
        }
      });
      dRows.push(makeDesc(m, sigTokens, stubs));
      dRowsFull.push(makeDesc(m, sigTokens, EMPTY_STUBS));
    }
    const cArr = `${U}_${upper(kind)}S`;
    const dArr = `${U}_${upper(kind)}_DESCS`;
    lines.push(`    static ${cArr}: SyncSlice<[WlMessage; ${msgs.length}]> = SyncSlice([${cRows.join(", ")}]);`);
    if (anyStubbed) {
      lines.push(`    ${EXTENDED_CFG}`);
      lines.push(`    static ${dArr}: [MessageDesc; ${msgs.length}] = [${dRowsFull.join(", ")}];`);
      lines.push(`    #[cfg(not(feature = "wayland"))]`);
      lines.push(`    static ${dArr}: [MessageDesc; ${msgs.length}] = [${dRows.join(", ")}];`);
    } else {
      lines.push(`    static ${dArr}: [MessageDesc; ${msgs.length}] = [${dRows.join(", ")}];`);
    }
    return { cPtr: `${cArr}.0.as_ptr()`, descSlice: `&${dArr}` };
  }

  const reqTbl = emitMsgTable(iface.requests, "req");
  const evtTbl = emitMsgTable(iface.events, "evt");
  lines.push(`    pub static ${U}_C_INTERFACE: WlInterface = WlInterface { name: c"${iface.name}".as_ptr(), version: ${iface.version}, method_count: ${iface.requests.length}, methods: ${reqTbl.cPtr}, event_count: ${iface.events.length}, events: ${evtTbl.cPtr} };`);
  lines.push(`    pub static ${U}_DESC: Interface = Interface { name: "${iface.name}", version: ${iface.version}, requests: ${reqTbl.descSlice}, events: ${evtTbl.descSlice}, c_ptr: &${U}_C_INTERFACE };`);

  // Event enum + parse_event_impl.
  if (iface.events.length === 0) {
    lines.push(`    #[derive(Debug)] #[non_exhaustive] pub enum Event {}`);
    lines.push(`    fn parse_event_impl(_: &Connection, msg: RawMessage, _: Option<Arc<dyn ObjectData>>) -> Result<(${T}, Event), DispatchError> { Err(bad_message::<${T}>(&msg)) }`);
  } else {
    lines.push(`    #[derive(Debug)] #[non_exhaustive] pub enum Event {`);
    for (const e of iface.events) {
      if (e.args.length === 0) {
        lines.push(`        ${camel(e.name)},`);
      } else {
        const fields = e.args.map((a) => {
          let ty;
          if (a.enum) ty = `WEnum<${enumRustType(a.enum)}>`;
          else if (a.type === "int") ty = "i32";
          else if (a.type === "uint") ty = "u32";
          else if (a.type === "fixed") ty = "f64";
          else if (a.type === "string") ty = "String";
          else if (a.type === "array") ty = "Vec<u8>";
          else if (a.type === "fd") ty = "OwnedFd";
          else if ((a.type === "object" || a.type === "new_id") && !a.interface) ty = "ObjectId";
          else if (a.type === "object" || a.type === "new_id") ty = `all::${a.interface}::${camel(a.interface)}`;
          if (a.allowNull) ty = `Option<${ty}>`;
          return `${ident(a.name)}: ${ty}`;
        });
        lines.push(`        ${camel(e.name)} { ${fields.join(", ")} },`);
      }
    }
    lines.push(`    }`);
    lines.push(`    fn parse_event_impl(conn: &Connection, msg: RawMessage, sdata: Option<Arc<dyn ObjectData>>) -> Result<(${T}, Event), DispatchError> {`);
    lines.push(`        let RawMessage { sender_id, opcode, args } = msg;`);
    lines.push(`        let err = || DispatchError::BadMessage { sender_id: sender_id.clone(), interface: "${iface.name}", opcode };`);
    if (iface.events.some((e) => e.args.length > 0)) lines.push(`        let mut it = args.into_iter();`);
    lines.push(`        let ev = match opcode {`);
    iface.events.forEach((e, idx) => {
      if (e.args.length === 0) {
        lines.push(`            ${idx} => Event::${camel(e.name)},`);
      } else {
        const assigns = e.args.map((a) => {
          const fn = ident(a.name);
          if (a.enum) {
            const pat = a.type === "int" ? "Arg::Int(v)" : "Arg::Uint(v)";
            return `${fn}: match it.next() { Some(${pat}) => WEnum::from(v as u32), _ => return Err(err()) }`;
          }
          switch (a.type) {
            case "int": return `${fn}: match it.next() { Some(Arg::Int(v)) => v, _ => return Err(err()) }`;
            case "uint": return `${fn}: match it.next() { Some(Arg::Uint(v)) => v, _ => return Err(err()) }`;
            case "fixed": return `${fn}: match it.next() { Some(Arg::Fixed(v)) => v as f64 / 256.0, _ => return Err(err()) }`;
            case "fd": return `${fn}: match it.next() { Some(Arg::Fd(v)) => v, _ => return Err(err()) }`;
            case "string": return a.allowNull
              ? `${fn}: match it.next() { Some(Arg::Str(v)) => v, _ => return Err(err()) }`
              : `${fn}: match it.next() { Some(Arg::Str(Some(v))) => v, _ => return Err(err()) }`;
            case "array": return a.allowNull
              ? `${fn}: match it.next() { Some(Arg::Array(v)) => if v.is_empty() { None } else { Some(v) }, _ => return Err(err()) }`
              : `${fn}: match it.next() { Some(Arg::Array(v)) => v, _ => return Err(err()) }`;
            case "object":
              if (!a.interface) return a.allowNull
                ? `${fn}: match it.next() { Some(Arg::Object(id)) => (!id.is_null()).then_some(id), _ => return Err(err()) }`
                : `${fn}: match it.next() { Some(Arg::Object(id)) => id, _ => return Err(err()) }`;
              return a.allowNull
                ? `${fn}: match it.next() { Some(Arg::Object(id)) => take_opt_proxy(conn, id).ok_or_else(err)?, _ => return Err(err()) }`
                : `${fn}: match it.next() { Some(Arg::Object(id)) => take_proxy(conn, id).ok_or_else(err)?, _ => return Err(err()) }`;
            case "new_id": return a.allowNull
              ? `${fn}: match it.next() { Some(Arg::NewId(id)) => take_opt_proxy(conn, id).ok_or_else(err)?, _ => return Err(err()) }`
              : `${fn}: match it.next() { Some(Arg::NewId(id)) => take_proxy(conn, id).ok_or_else(err)?, _ => return Err(err()) }`;
          }
        });
        lines.push(`            ${idx} => Event::${camel(e.name)} { ${assigns.join(", ")} },`);
      }
    });
    lines.push(`            _ => return Err(err()),`);
    lines.push(`        };`);
    lines.push(`        Ok((sender_proxy(conn, sender_id, sdata), ev))`);
    lines.push(`    }`);
  }

  lines.push(`    wl_proxy_struct!(${T}, ${U}_DESC);`);

  // Request helper methods.
  const methods = [];
  iface.requests.forEach((r, idx) => {
    const usesStub = r.args.some((a) => a.interface && stubs.has(a.interface));
    const mname = ident(r.name);
    const newIdArg = r.args.find((a) => a.type === "new_id");
    const params = [];
    const locals = [];
    const sendArgs = [];
    let arrIdx = 0;
    for (const a of r.args) {
      if (a.type === "new_id") {
        if (!a.interface) {
          params.push("version: u32");
          sendArgs.push(
            `SendArg::Str(Some(to_cstring(I::interface().name.to_owned())))`,
            `SendArg::Uint(version)`,
            `SendArg::NewId`,
          );
        } else {
          sendArgs.push(`SendArg::NewId`);
        }
        continue;
      }
      const an = ident(a.name);
      if (a.enum) {
        params.push(`${an}: ${enumRustType(a.enum)}`);
        sendArgs.push(a.type === "int" ? `SendArg::Int(u32::from(${an}) as i32)` : `SendArg::Uint(u32::from(${an}))`);
        continue;
      }
      switch (a.type) {
        case "int": params.push(`${an}: i32`); sendArgs.push(`SendArg::Int(${an})`); break;
        case "uint": params.push(`${an}: u32`); sendArgs.push(`SendArg::Uint(${an})`); break;
        case "fixed": params.push(`${an}: f64`); sendArgs.push(`SendArg::Fixed((${an} * 256.0) as i32)`); break;
        case "fd": params.push(`${an}: BorrowedFd<'_>`); sendArgs.push(`SendArg::Fd(${an}.as_raw_fd())`); break;
        case "string":
          if (a.allowNull) {
            params.push(`${an}: Option<String>`);
            sendArgs.push(`SendArg::Str(${an}.map(to_cstring))`);
          } else {
            params.push(`${an}: String`);
            sendArgs.push(`SendArg::Str(Some(to_cstring(${an})))`);
          }
          break;
        case "array": {
          const lv = `_a${arrIdx++}`;
          if (a.allowNull) {
            params.push(`${an}: Option<Vec<u8>>`);
            locals.push(`let ${lv} = ${an}.unwrap_or_default();`);
          } else {
            params.push(`${an}: Vec<u8>`);
            locals.push(`let ${lv} = ${an};`);
          }
          sendArgs.push(`SendArg::Array(&${lv})`);
          break;
        }
        case "object": {
          const ot = `all::${a.interface}::${camel(a.interface)}`;
          if (a.allowNull) {
            params.push(`${an}: Option<&${ot}>`);
            sendArgs.push(
              external
                ? `SendArg::Object(${an}.map(__wl_object_id))`
                : `SendArg::Object(${an}.map(|o| &o.inner.id))`,
            );
          } else {
            params.push(`${an}: &${ot}`);
            sendArgs.push(
              external
                ? `SendArg::Object(Some(__wl_object_id(${an})))`
                : `SendArg::Object(Some(&${an}.inner.id))`,
            );
          }
          break;
        }
      }
    }
    const pStr = params.length ? `, ${params.join(", ")}` : "";
    const lStr = locals.length ? `${locals.join(" ")} ` : "";
    if (usesStub) methods.push(`        ${EXTENDED_CFG}`);
    if (!newIdArg) {
      methods.push(`        pub fn ${mname}(&self${pStr}) { ${lStr}self.inner.send(${idx}, &[${sendArgs.join(", ")}]); }`);
    } else if (newIdArg.interface) {
      const ct = `all::${newIdArg.interface}::${camel(newIdArg.interface)}`;
      methods.push(`        pub fn ${mname}<U: Send + Sync + 'static, D: Dispatch<${ct}, U> + 'static>(&self${pStr}, qh: &QueueHandle<D>, udata: U) -> ${ct} { ${lStr}self.inner.send_ctor(${idx}, &[${sendArgs.join(", ")}], qh.make_data::<${ct}, U>(udata), None) }`);
    } else {
      methods.push(`        pub fn ${mname}<I: Proxy + 'static, U: Send + Sync + 'static, D: Dispatch<I, U> + 'static>(&self${pStr}, qh: &QueueHandle<D>, udata: U) -> I { ${lStr}self.inner.send_ctor(${idx}, &[${sendArgs.join(", ")}], qh.make_data::<I, U>(udata), Some(version)) }`);
    }
  });
  if (methods.length > 0) {
    lines.push(`    impl ${T} {`);
    lines.push(...methods);
    lines.push(`    }`);
  }
  lines.push(`}`);
  return lines.join("\n");
}

function parseProtocolInterfaces(xmlPath, { skipCore = false } = {}) {
  const doc = parseXml(readFileSync(xmlPath, "utf8"));
  if (!doc) throw new Error(`empty or invalid protocol XML: ${xmlPath}`);
  const out = [];
  for (const c of doc.children) {
    if (c.tag !== "interface") continue;
    if (skipCore && SKIP_CORE.has(c.attrs.name)) continue;
    out.push({
      name: c.attrs.name,
      version: Number(c.attrs.version),
      requests: c.children.filter((x) => x.tag === "request").map((x) => ({
        name: x.attrs.name,
        since: Number(x.attrs.since || 1),
        isDestructor: x.attrs.type === "destructor",
        args: x.children.filter((a) => a.tag === "arg").map((a) => ({
          name: a.attrs.name, type: a.attrs.type, interface: a.attrs.interface || null,
          allowNull: a.attrs["allow-null"] === "true", enum: a.attrs.enum || null,
        })),
      })),
      events: c.children.filter((x) => x.tag === "event").map((x) => ({
        name: x.attrs.name,
        since: Number(x.attrs.since || 1),
        isDestructor: x.attrs.type === "destructor",
        args: x.children.filter((a) => a.tag === "arg").map((a) => ({
          name: a.attrs.name, type: a.attrs.type, interface: a.attrs.interface || null,
          allowNull: a.attrs["allow-null"] === "true", enum: a.attrs.enum || null,
        })),
      })),
      enums: c.children.filter((x) => x.tag === "enum").map((x) => ({
        name: x.attrs.name,
        bitfield: x.attrs.bitfield === "true",
        entries: x.children.filter((e) => e.tag === "entry").map((e) => ({
          name: e.attrs.name,
          value: (e.attrs.value.startsWith("0x") || e.attrs.value.startsWith("0X")
            ? parseInt(e.attrs.value, 16) : parseInt(e.attrs.value, 10)) >>> 0,
        })),
      })),
    });
  }
  return out;
}

function collectExternalXmls(inputs) {
  const out = [];
  for (const r of inputs) {
    const p = resolve(r);
    if (statSync(p).isDirectory()) {
      const found = new Map();
      walkXmls(p, found);
      for (const name of [...found.keys()].sort()) out.push(found.get(name));
    } else {
      out.push(p);
    }
  }
  return out;
}

function generateExternal({ outFile, cratePath, imports, inputs }) {
  const xmlPaths = collectExternalXmls(inputs);
  if (xmlPaths.length === 0) throw new Error("no protocol XML files found");
  const ifaceMap = new Map();
  for (const p of xmlPaths) {
    for (const iface of parseProtocolInterfaces(p)) {
      if (ifaceMap.has(iface.name)) {
        throw new Error(`duplicate interface ${iface.name} in ${p}`);
      }
      ifaceMap.set(iface.name, iface);
    }
  }
  const ifaceNames = [...ifaceMap.keys()];
  const importAliases = imports.map((imp, i) => `use ${imp} as __import_${i};`);
  const allImports = imports.map((_, i) => `    pub use super::__import_${i}::*;`);
  const headerLines = [
    "// @generated by `tools/gen-wayland-protocols.mjs` — do not edit by hand.",
    "#![allow(dead_code, unused_imports, unused_variables, clippy::all, clippy::pedantic)]",
    "",
    "use core::ptr;",
    "use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd};",
    "use std::sync::Arc;",
    "",
    `use ${cratePath}::__bindings::all as __wl_builtin;`,
    `use ${cratePath}::__bindings::ffi::{self, SyncSlice, WlInterface, WlMessage};`,
    `use ${cratePath}::__bindings::{`,
    "    Arg, ArgType, Connection, Dispatch, DispatchError, Interface, MessageDesc, ObjectData,",
    "    ObjectId, Proxy, QueueHandle, RawMessage, SendArg, WEnum, bad_message,",
    "    object_id as __wl_object_id, sender_proxy, take_opt_proxy, take_proxy, to_cstring,",
    "    wl_bits, wl_enum, wl_proxy_struct,",
    "};",
    ...importAliases,
    "",
    "mod all {",
    "    pub use super::__wl_builtin::*;",
    ...allImports,
    ...(ifaceNames.length > 0 ? [`    pub use super::{${ifaceNames.join(", ")}};`] : []),
    "}",
    "",
  ];
  const emptyStubs = new Map();
  const body = [...ifaceMap.values()]
    .map((iface) => emitInterface(iface, { external: true, stubs: emptyStubs }))
    .join("\n\n");
  const content = headerLines.join("\n") + (body ? `\n${body}\n` : "");
  mkdirSync(dirname(outFile), { recursive: true });
  writeFileSync(outFile, content);
  console.log(
    JSON.stringify(
      {
        outFile,
        totalInterfaces: ifaceNames.length,
        lines: content.split("\n").length - 1,
      },
      null,
      2,
    ),
  );
}

function printUsage() {
  console.error(
    [
      "usage:",
      "  bun tools/gen-wayland-protocols.mjs [--out <dir>] <xml-root>...",
      "  node tools/gen-wayland-protocols.mjs --external --out <file.rs> [--crate-path <path>] [--import <mod-path>]... <protocol.xml>...",
    ].join("\n"),
  );
}

function main() {
  const args = process.argv.slice(2);
  let outArg = null;
  let onlyBucket = null;
  let external = false;
  let cratePath = "rune_wayland";
  const imports = [];
  const roots = [];
  const needValue = (flag, idx) => {
    if (idx >= args.length) {
      console.error(`missing value for ${flag}`);
      printUsage();
      process.exit(2);
    }
    return args[idx];
  };
  for (let i = 0; i < args.length; i++) {
    const a = args[i];
    if (a === "--out") outArg = resolve(needValue(a, ++i));
    else if (a === "--only") onlyBucket = needValue(a, ++i);
    else if (a === "--external") external = true;
    else if (a === "--crate-path") cratePath = needValue(a, ++i);
    else if (a === "--import") imports.push(needValue(a, ++i));
    else if (a === "--help" || a === "-h") {
      printUsage();
      process.exit(0);
    } else if (a.startsWith("--")) {
      console.error(`unknown option: ${a}`);
      printUsage();
      process.exit(2);
    } else {
      roots.push(a);
    }
  }
  if (roots.length === 0 || (external && !outArg)) {
    printUsage();
    process.exit(2);
  }
  if (external) {
    generateExternal({ outFile: outArg, cratePath, imports, inputs: roots });
    return;
  }
  const outDir = outArg ?? resolve("crates/rune-wayland/src/proto");
  const xmlMap = new Map();
  for (const r of roots) walkXmls(resolve(r), xmlMap);
  for (const name of CORE_PROTOCOLS) {
    if (!TARGET_XMLS.includes(name)) throw new Error(`unknown core protocol XML: ${name}`);
  }
  if (onlyBucket !== null && !Object.hasOwn(BUCKETS, onlyBucket)) {
    throw new Error(`unknown bucket: ${onlyBucket}`);
  }
  const ifaceMap = new Map();
  const coreInterfaces = new Set();
  for (const name of TARGET_XMLS) {
    const p = xmlMap.get(name);
    if (!p) {
      if (onlyBucket !== null) continue;
      throw new Error(`missing XML: ${name}`);
    }
    const isCoreProtocol = CORE_PROTOCOLS.has(name);
    for (const iface of parseProtocolInterfaces(p, { skipCore: name === "wayland.xml" })) {
      if (isCoreProtocol) coreInterfaces.add(iface.name);
      ifaceMap.set(iface.name, iface);
    }
  }

  mkdirSync(outDir, { recursive: true });
  const assigned = new Set();
  const headerLines = [
    "// @generated by `tools/gen-wayland-protocols.mjs` — do not edit by hand.",
    "#![allow(dead_code, unused_imports, unused_variables, clippy::all, clippy::pedantic)]",
    "",
    "use core::ptr;",
    "use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd};",
    "use std::sync::Arc;",
    "",
    "use super::all;",
    "use crate::ffi::{self, SyncSlice, WlInterface, WlMessage};",
    "use crate::macros::{wl_bits, wl_enum, wl_proxy_struct};",
    "use crate::queue::{Connection, QueueHandle};",
    "use crate::types::{",
    "    Arg, ArgType, Dispatch, DispatchError, Interface, MessageDesc, ObjectData, ObjectId, Proxy, RawMessage,",
    "    SendArg, WEnum, bad_message, sender_proxy, take_opt_proxy, take_proxy, to_cstring,",
    "};",
    "",
  ];
  const header = headerLines.join("\n");
  const mixedHeader = [
    headerLines[0],
    `// Note: \`${EXTENDED_CFG}\` gates on extended interfaces preserve the \`wayland-core\` split.`,
    ...headerLines.slice(1),
  ].join("\n");

  const stats = {};
  const bucketEntries = onlyBucket !== null
    ? [[onlyBucket, BUCKETS[onlyBucket]]]
    : Object.entries(BUCKETS);
  for (const [bucket, names] of bucketEntries) {
    const isMixed =
      names.some((n) => coreInterfaces.has(n)) && names.some((n) => !coreInterfaces.has(n));
    const body = names.map((n) => {
      const iface = ifaceMap.get(n);
      if (!iface) throw new Error(`missing interface ${n} for bucket ${bucket}`);
      assigned.add(n);
      const code = emitInterface(iface, { stubs: coreInterfaces.has(n) ? EXTENDED_STUBS : EMPTY_STUBS });
      if (KDE_BLUR_INTERFACES.has(n)) return `${KDE_BLUR_CFG}\n${code}`;
      return isMixed && !coreInterfaces.has(n) ? `${EXTENDED_CFG}\n${code}` : code;
    }).join("\n\n");
    const content = (isMixed ? mixedHeader : header) + body + "\n";
    writeFileSync(join(outDir, `${bucket}.rs`), content);
    stats[`${bucket}.rs`] = content.split("\n").length - 1;
  }

  if (onlyBucket !== null) {
    console.log(JSON.stringify({ onlyBucket, totalInterfaces: assigned.size, stats }, null, 2));
    return;
  }

  const unassigned = [...ifaceMap.keys()].filter((k) => !assigned.has(k));
  if (unassigned.length > 0) throw new Error(`unassigned interfaces: ${unassigned.join(", ")}`);

  const modDecls = Object.entries(BUCKETS).map(([b, names]) =>
    names.some((n) => coreInterfaces.has(n))
      ? `pub(crate) mod ${b};`
      : `${EXTENDED_CFG}\npub(crate) mod ${b};`,
  );
  const allReexports = Object.entries(BUCKETS)
    .flatMap(([b, names]) => {
      const coreNames = names.filter((n) => coreInterfaces.has(n));
      const extNames = names.filter((n) => !coreInterfaces.has(n) && !KDE_BLUR_INTERFACES.has(n));
      const kdeBlurNames = names.filter((n) => KDE_BLUR_INTERFACES.has(n));
      const lines = [];
      if (coreNames.length > 0) lines.push(`    pub use super::${b}::{${coreNames.join(", ")}};`);
      if (extNames.length > 0) {
        lines.push(`    ${EXTENDED_CFG}`);
        lines.push(`    pub use super::${b}::{${extNames.join(", ")}};`);
      }
      if (kdeBlurNames.length > 0) {
        lines.push(`    ${KDE_BLUR_CFG}`);
        lines.push(`    pub use super::${b}::{${kdeBlurNames.join(", ")}};`);
      }
      return lines;
    })
    .join("\n");
  const allIfaces = [...assigned]
    .map((n) =>
      coreInterfaces.has(n)
        ? `    &all::${n}::${upper(n)}_DESC,`
        : `    ${KDE_BLUR_INTERFACES.has(n) ? KDE_BLUR_CFG : EXTENDED_CFG}\n    &all::${n}::${upper(n)}_DESC,`,
    )
    .join("\n");
  const coreIfaceCount = [...assigned].filter((n) => coreInterfaces.has(n)).length;
  const extIfaceCount = assigned.size - coreIfaceCount;
  const modRs = [
    "// @generated by `tools/gen-wayland-protocols.mjs` — do not edit by hand.",
    `// Note: \`${EXTENDED_CFG}\` gates separate the ${TARGET_XMLS.length - CORE_PROTOCOLS.size} extended protocols (${extIfaceCount} interfaces)`,
    `// from the ${CORE_PROTOCOLS.size} core desktop protocols (${coreIfaceCount} interfaces) enabled by \`wayland-core\`.`,
    ...modDecls,
    "",
    "pub(crate) mod all {",
    allReexports,
    "}",
    "",
    `#[cfg(test)]`,
    `pub(crate) static ALL_INTERFACES: &[&crate::types::Interface] = &[`,
    allIfaces,
    `];`,
    "",
  ].join("\n");
  writeFileSync(join(outDir, "mod.rs"), modRs);
  stats["mod.rs"] = modRs.split("\n").length - 1;
  console.log(
    JSON.stringify(
      {
        totalInterfaces: assigned.size,
        coreInterfaces: coreIfaceCount,
        extendedInterfaces: extIfaceCount,
        stats,
      },
      null,
      2,
    ),
  );
}

main();