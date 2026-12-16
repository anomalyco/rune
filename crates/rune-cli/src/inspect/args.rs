#![forbid(unsafe_code)]

//! Typed CLI argument structures and help text for `rune inspect`.

use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectMcpArgs {
    pub socket: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectHelloArgs {
    pub socket: PathBuf,
    pub compact: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectWindowsArgs {
    pub socket: PathBuf,
    pub compact: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectTreeArgs {
    pub socket: PathBuf,
    pub window: Option<String>,
    pub compact: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectTreeDiffArgs {
    pub socket: PathBuf,
    pub window: Option<String>,
    pub since_revision: Option<u64>,
    pub allow_keys: Vec<String>,
    pub compact: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct InspectA11yAuditArgs {
    pub socket: PathBuf,
    pub window: Option<String>,
    pub contrast: bool,
    pub min_target_size: Option<f32>,
    pub disable: Vec<String>,
    pub allow_keys: Vec<String>,
    pub compact: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InspectActionTarget {
    NodeId(u32),
    Key(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct InspectActionArgs {
    pub socket: PathBuf,
    pub window: Option<String>,
    pub revision: u64,
    pub target: InspectActionTarget,
    pub action: String,
    pub custom_id: Option<String>,
    pub await_frame: Option<bool>,
    pub timeout: Option<f64>,
    pub compact: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InspectJsonSource {
    Inline(String),
    File(PathBuf),
    Stdin,
}

#[derive(Debug, Clone, PartialEq)]
pub struct InspectInputArgs {
    pub socket: PathBuf,
    pub window: Option<String>,
    pub source: InspectJsonSource,
    pub await_frame: Option<bool>,
    pub timeout: Option<f64>,
    pub compact: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct InspectSnapArgs {
    pub socket: PathBuf,
    pub out: PathBuf,
    pub window: Option<String>,
    pub rect: Option<[f32; 4]>,
    pub compact: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectCaptureSaveArgs {
    pub socket: PathBuf,
    pub out: PathBuf,
    pub window: Option<String>,
    pub max_bytes: Option<usize>,
    pub build_id: Option<String>,
    pub allow_keys: Vec<String>,
    pub compact: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct InspectWaitArgs {
    pub socket: PathBuf,
    pub window: Option<String>,
    pub key: Option<String>,
    pub text: Option<String>,
    pub idle: bool,
    pub frame: Option<u64>,
    pub timeout: Option<f64>,
    pub compact: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct InspectClockArgs {
    pub socket: PathBuf,
    pub window: Option<String>,
    pub mode: Option<String>,
    pub advance: Option<f64>,
    pub await_frame: Option<bool>,
    pub timeout: Option<f64>,
    pub compact: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectCallArgs {
    pub socket: PathBuf,
    pub method: String,
    pub params: Option<InspectJsonSource>,
    pub compact: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum InspectCommand {
    Mcp(InspectMcpArgs),
    Hello(InspectHelloArgs),
    Windows(InspectWindowsArgs),
    Tree(InspectTreeArgs),
    TreeDiff(InspectTreeDiffArgs),
    A11yAudit(InspectA11yAuditArgs),
    Action(InspectActionArgs),
    Input(InspectInputArgs),
    Snap(InspectSnapArgs),
    CaptureSave(InspectCaptureSaveArgs),
    Wait(InspectWaitArgs),
    Clock(InspectClockArgs),
    Call(InspectCallArgs),
}

pub const INSPECT_HELP: &str = "Live inspector CLI and MCP adapter over Unix sockets and Windows named pipes.

Usage:
  rune inspect [--socket <path>] <subcommand> [options]

Subcommands:
  mcp           Run stdio MCP JSON-RPC 2.0 adapter over the inspect socket
  hello         Query protocol version, transport, supported methods, and windows
  windows       List open windows with frame counts, revisions, and clock mode
  tree          Dump a window's element tree and record its semantic revision
  tree-diff     Return an incremental privacy-safe semantic tree delta
  a11y-audit    Audit a window's accessibility tree for WCAG 2.2 AA issues
  action        Dispatch a revision-fenced semantic accessibility action
  input         Inject synthetic pointer, wheel, keyboard, text, IME, or file events
  snap          Capture a window PNG screenshot off the UI thread
  capture-save  Save a bounded privacy-safe .runecap diagnostic bundle
  wait          Wait for a deterministic element, text, idle, or frame condition
  clock         Inspect, switch, or advance a window's virtual frame clock
  call          Send a raw JSON-RPC 2.0 method and JSON object params

Common options:
  --socket <path>         Unix socket path or Windows named pipe (\\\\.\\pipe\\<name>)
  --compact               Print single-line compact JSON instead of pretty JSON
  -h, --help              Show this help message

Subcommand options:
  tree:          [--window <key>]
  tree-diff:     [--window <key>] [--since-revision <n>] [--allow-key <k>...]
  a11y-audit:    [--window <key>] [--contrast] [--min-target <pt>] [--disable <rule>...]
                 [--allow-key <k>...]
  action:        --revision <n> (--node-id <id> | --key <key>) <action>
                 [--custom-id <id>] [--window <key>] [--no-await-frame] [--timeout <s>]
  input:         (<events-json> | --file <path> | --stdin) [--window <key>]
                 [--no-await-frame] [--timeout <s>]
  snap:          <out.png> [--window <key>] [--rect X,Y,W,H]
  capture-save:  <out.runecap> [--window <key>] [--max-bytes <n>] [--build-id <id>]
                 [--allow-key <k>...]
  wait:          [--window <key>] [--key <key>] [--text <substr>] [--idle]
                 [--frame <n>] [--timeout <s>]
  clock:         [--window <key>] [--mode <wall|virtual>] [--advance <s>]
                 [--no-await-frame] [--timeout <s>]
  call:          <method> [<params-json> | --params <json> | --file <path> | --stdin]

Notes:
  Prints the JSON-RPC result to stdout and exits non-zero on transport or JSON-RPC errors.
";