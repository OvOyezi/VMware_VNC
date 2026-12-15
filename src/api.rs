use crate::{
    config,
    frame::Rect,
    input::{EntryMode, MouseButton, ScrollDirection},
    picture::{ImageFormat, Point},
    session::{ImeMode, KeyboardField, PasteKey, TextMethod, WaitCondition},
};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

fn default_png() -> ImageFormat {
    ImageFormat::Png
}
fn default_quality() -> u8 {
    80
}
fn default_zoom() -> u32 {
    4
}
fn default_button() -> MouseButton {
    MouseButton::Left
}
fn default_one() -> u32 {
    1
}
fn default_entry_mode() -> EntryMode {
    EntryMode::Direct
}
fn default_text_method() -> TextMethod {
    TextMethod::Auto
}
fn default_paste_key() -> PasteKey {
    PasteKey::CtrlV
}
fn default_wait_condition() -> WaitCondition {
    WaitCondition::Stable
}
fn default_wait_timeout() -> f64 {
    10.0
}
fn default_interval() -> f64 {
    0.25
}
fn default_stable_for() -> f64 {
    0.5
}
fn default_wait_threshold() -> u8 {
    8
}
fn default_ratio() -> f64 {
    0.001
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmptyArgs {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectArgs {
    pub session_id: String,
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub port: u16,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub profile: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatusArgs {
    pub session_id: String,
    #[serde(default)]
    pub keyboard_fields: Option<Vec<KeyboardField>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionTarget {
    pub session_id: String,
    pub connection_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScreenshotArgs {
    pub session_id: String,
    pub connection_id: String,
    #[serde(default = "default_png")]
    pub image_format: ImageFormat,
    #[serde(default = "default_quality")]
    pub quality: u8,
    #[serde(default)]
    pub region: Option<Rect>,
    #[serde(default)]
    pub remember: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InspectArgs {
    pub session_id: String,
    pub connection_id: String,
    #[serde(default)]
    pub region: Option<Rect>,
    #[serde(default)]
    pub reference_id: Option<String>,
    #[serde(default)]
    pub points: Option<Vec<Point>>,
    #[serde(default)]
    pub detail_region: Option<Rect>,
    #[serde(default = "default_zoom")]
    pub zoom: u32,
    #[serde(default)]
    pub pixel_threshold: u8,
    #[serde(default)]
    pub frame_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WaitForArgs {
    pub session_id: String,
    pub connection_id: String,
    #[serde(default = "default_wait_condition")]
    pub condition: WaitCondition,
    #[serde(default)]
    pub reference_id: Option<String>,
    #[serde(default)]
    pub region: Option<Rect>,
    #[serde(default = "default_wait_timeout")]
    pub timeout: f64,
    #[serde(default = "default_interval")]
    pub interval: f64,
    #[serde(default = "default_stable_for")]
    pub stable_for: f64,
    #[serde(default = "default_wait_threshold")]
    pub pixel_threshold: u8,
    #[serde(default = "default_ratio")]
    pub max_changed_ratio: f64,
    #[serde(default = "default_png")]
    pub image_format: ImageFormat,
    #[serde(default = "default_quality")]
    pub quality: u8,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MoveArgs {
    pub session_id: String,
    pub connection_id: String,
    pub x: u32,
    pub y: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClickArgs {
    pub session_id: String,
    pub connection_id: String,
    pub x: u32,
    pub y: u32,
    #[serde(default = "default_button")]
    pub button: MouseButton,
    #[serde(default = "default_one")]
    pub count: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClickIfMatchesArgs {
    pub session_id: String,
    pub connection_id: String,
    pub x: u32,
    pub y: u32,
    #[serde(default = "default_button")]
    pub button: MouseButton,
    pub reference_id: String,
    #[serde(default)]
    pub region: Option<Rect>,
    #[serde(default)]
    pub pixel_threshold: u8,
    #[serde(default)]
    pub verify_after_move: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DragArgs {
    pub session_id: String,
    pub connection_id: String,
    pub x1: u32,
    pub y1: u32,
    pub x2: u32,
    pub y2: u32,
    #[serde(default = "default_button")]
    pub button: MouseButton,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScrollArgs {
    pub session_id: String,
    pub connection_id: String,
    pub x: u32,
    pub y: u32,
    pub direction: ScrollDirection,
    #[serde(default = "default_one")]
    pub amount: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyArgs {
    pub session_id: String,
    pub connection_id: String,
    pub key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MouseButtonArgs {
    pub session_id: String,
    pub connection_id: String,
    pub x: u32,
    pub y: u32,
    #[serde(default = "default_button")]
    pub button: MouseButton,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TypeKeysArgs {
    pub session_id: String,
    pub connection_id: String,
    pub text: String,
    #[serde(default)]
    pub delay_ms: u64,
    #[serde(default = "default_entry_mode")]
    pub entry_mode: EntryMode,
    #[serde(default)]
    pub expect_caps_lock: Option<bool>,
    #[serde(default)]
    pub ime_mode: Option<ImeMode>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextArgs {
    pub session_id: String,
    pub connection_id: String,
    pub text: String,
    #[serde(default = "default_text_method")]
    pub method: TextMethod,
    #[serde(default = "default_paste_key")]
    pub paste_key: PasteKey,
    #[serde(default)]
    pub focus_x: Option<u32>,
    #[serde(default)]
    pub focus_y: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipboardSetArgs {
    pub session_id: String,
    pub connection_id: String,
    pub text: String,
}

pub enum ToolCall {
    Connect(ConnectArgs),
    Sessions,
    Profiles,
    Diagnostics,
    Status(StatusArgs),
    Disconnect(SessionTarget),
    Screenshot(ScreenshotArgs),
    Inspect(InspectArgs),
    WaitFor(WaitForArgs),
    Move(MoveArgs),
    Click(ClickArgs),
    ClickIfMatches(ClickIfMatchesArgs),
    Drag(DragArgs),
    Scroll(ScrollArgs),
    Keypress(KeyArgs),
    KeyDown(KeyArgs),
    KeyUp(KeyArgs),
    MouseDown(MouseButtonArgs),
    MouseUp(MouseButtonArgs),
    TypeKeys(TypeKeysArgs),
    Text(TextArgs),
    ClipboardGet(SessionTarget),
    ClipboardSet(ClipboardSetArgs),
}

fn validate_rect(r: Option<Rect>) -> Result<()> {
    if let Some(r) = r {
        ensure!(r.width > 0 && r.height > 0, "region has no pixels");
    }
    Ok(())
}

fn parse_typed<T: for<'de> Deserialize<'de>>(raw: Value) -> Result<T> {
    ensure!(raw.is_object(), "expected an argument object");
    serde_json::from_value(raw).context("invalid tool arguments")
}

pub fn parse_tool(name: &str, raw: Value) -> Result<ToolCall> {
    let call = match name {
        "vnc_connect" => {
            let a: ConnectArgs = parse_typed(raw)?;
            ensure!(config::valid_name(&a.session_id), "invalid session ID");
            ToolCall::Connect(a)
        }
        "vnc_sessions" => {
            let _: EmptyArgs = parse_typed(raw)?;
            ToolCall::Sessions
        }
        "vnc_profiles" => {
            let _: EmptyArgs = parse_typed(raw)?;
            ToolCall::Profiles
        }
        "vnc_diagnostics" => {
            let _: EmptyArgs = parse_typed(raw)?;
            ToolCall::Diagnostics
        }
        "vnc_status" => {
            let a: StatusArgs = parse_typed(raw)?;
            ensure!(config::valid_name(&a.session_id), "invalid session ID");
            if let Some(fields) = &a.keyboard_fields {
                ensure!(!fields.is_empty(), "keyboard_fields must not be empty");
            }
            ToolCall::Status(a)
        }
        "vnc_disconnect" => {
            let a: SessionTarget = parse_typed(raw)?;
            ensure!(config::valid_name(&a.session_id), "invalid session ID");
            ToolCall::Disconnect(a)
        }
        "vnc_screenshot" => {
            let a: ScreenshotArgs = parse_typed(raw)?;
            ensure!(config::valid_name(&a.session_id), "invalid session ID");
            validate_rect(a.region)?;
            ToolCall::Screenshot(a)
        }
        "vnc_inspect" => {
            let a: InspectArgs = parse_typed(raw)?;
            ensure!(config::valid_name(&a.session_id), "invalid session ID");
            validate_rect(a.region)?;
            validate_rect(a.detail_region)?;
            ToolCall::Inspect(a)
        }
        "vnc_wait_for" => {
            let a: WaitForArgs = parse_typed(raw)?;
            ensure!(config::valid_name(&a.session_id), "invalid session ID");
            validate_rect(a.region)?;
            ensure!(
                a.timeout.is_finite()
                    && a.interval.is_finite()
                    && a.stable_for.is_finite()
                    && a.max_changed_ratio.is_finite(),
                "numeric arguments must be finite"
            );
            ToolCall::WaitFor(a)
        }
        "vnc_move" => {
            let a: MoveArgs = parse_typed(raw)?;
            ensure!(config::valid_name(&a.session_id), "invalid session ID");
            ToolCall::Move(a)
        }
        "vnc_click" => {
            let a: ClickArgs = parse_typed(raw)?;
            ensure!(config::valid_name(&a.session_id), "invalid session ID");
            ToolCall::Click(a)
        }
        "vnc_click_if_matches" => {
            let a: ClickIfMatchesArgs = parse_typed(raw)?;
            ensure!(config::valid_name(&a.session_id), "invalid session ID");
            validate_rect(a.region)?;
            ToolCall::ClickIfMatches(a)
        }
        "vnc_drag" => {
            let a: DragArgs = parse_typed(raw)?;
            ensure!(config::valid_name(&a.session_id), "invalid session ID");
            ToolCall::Drag(a)
        }
        "vnc_scroll" => {
            let a: ScrollArgs = parse_typed(raw)?;
            ensure!(config::valid_name(&a.session_id), "invalid session ID");
            ToolCall::Scroll(a)
        }
        "vnc_keypress" => {
            let a: KeyArgs = parse_typed(raw)?;
            ensure!(config::valid_name(&a.session_id), "invalid session ID");
            ToolCall::Keypress(a)
        }
        "vnc_key_down" => {
            let a: KeyArgs = parse_typed(raw)?;
            ensure!(config::valid_name(&a.session_id), "invalid session ID");
            ToolCall::KeyDown(a)
        }
        "vnc_key_up" => {
            let a: KeyArgs = parse_typed(raw)?;
            ensure!(config::valid_name(&a.session_id), "invalid session ID");
            ToolCall::KeyUp(a)
        }
        "vnc_mouse_down" => {
            let a: MouseButtonArgs = parse_typed(raw)?;
            ensure!(config::valid_name(&a.session_id), "invalid session ID");
            ToolCall::MouseDown(a)
        }
        "vnc_mouse_up" => {
            let a: MouseButtonArgs = parse_typed(raw)?;
            ensure!(config::valid_name(&a.session_id), "invalid session ID");
            ToolCall::MouseUp(a)
        }
        "vnc_type_keys" => {
            let a: TypeKeysArgs = parse_typed(raw)?;
            ensure!(config::valid_name(&a.session_id), "invalid session ID");
            ToolCall::TypeKeys(a)
        }
        "vnc_text" => {
            let a: TextArgs = parse_typed(raw)?;
            ensure!(config::valid_name(&a.session_id), "invalid session ID");
            ensure!(
                a.focus_x.is_some() == a.focus_y.is_some(),
                "supply both focus_x and focus_y"
            );
            ToolCall::Text(a)
        }
        "vnc_clipboard_get" => {
            let a: SessionTarget = parse_typed(raw)?;
            ensure!(config::valid_name(&a.session_id), "invalid session ID");
            ToolCall::ClipboardGet(a)
        }
        "vnc_clipboard_set" => {
            let a: ClipboardSetArgs = parse_typed(raw)?;
            ensure!(config::valid_name(&a.session_id), "invalid session ID");
            ToolCall::ClipboardSet(a)
        }
        _ => bail!("unknown tool"),
    };
    Ok(call)
}

#[derive(Clone)]
pub struct Spec {
    pub description: &'static str,
    pub schema: Map<String, Value>,
}

fn geometry_schema(names: &[&str]) -> Value {
    let mut properties = Map::new();
    for &name in names {
        let description = match name {
            "width" | "height" => "Size in pixels, at least 1.",
            _ => "Native desktop coordinate, 0 or greater.",
        };
        properties.insert(
            name.into(),
            json!({"type": "integer", "description": description}),
        );
    }
    json!({"type": "object", "properties": properties, "required": names, "additionalProperties": false})
}

fn field_schema(name: &str) -> (Value, bool) {
    let req = |s: Value| (s, true);
    let opt = |s: Value| (s, false);
    let string_def = |d: &str| opt(json!({"type": "string", "default": d}));
    let int_def = |n: i64| opt(json!({"type": "integer", "default": n}));
    let num_def = |x: f64| opt(json!({"type": "number", "default": x}));
    let choice = |v: &[&str], d: &str| opt(json!({"type": "string", "enum": v, "default": d}));
    match name {
        "session_id" => req(json!({"type": "string", "description": "Named session identifier."})),
        "connection_id" => {
            req(json!({"type": "string", "description": "Connection ID returned by vnc_connect."}))
        }
        "text" | "key" | "reference_id_req" => req(json!({"type": "string"})),
        "direction" => req(json!({"type": "string", "enum": ["up", "down", "left", "right"]})),
        "x" | "y" | "x1" | "y1" | "x2" | "y2" => req(json!({"type": "integer"})),
        "host" | "url" | "password" | "profile" => string_def(""),
        "button" => choice(&["left", "middle", "right"], "left"),
        "frame_id" | "reference_id" => opt(json!({"type": "string"})),
        "focus_x" | "focus_y" => opt(json!({"type": "integer"})),
        "expect_caps_lock" => opt(json!({"type": "boolean"})),
        "ime_mode" => opt(json!({
            "type": "string",
            "enum": ["alphanumeric", "native"],
            "description": "Switch Windows guest IME mode via a bound Windows guest profile before typing."
        })),
        "entry_mode" => choice(&["direct", "win-alt"], "direct"),
        "method" => choice(&["auto", "clipboard", "guest", "guest-unicode"], "auto"),
        "paste_key" => choice(
            &["ctrl-v", "ctrl-shift-v", "shift-insert", "meta-v"],
            "ctrl-v",
        ),
        "image_format" => choice(&["jpeg", "png"], "png"),
        "condition" => choice(&["changed", "matches", "stable"], "stable"),
        "quality" => int_def(80),
        "zoom" => int_def(4),
        "count" | "amount" => int_def(1),
        "delay_ms" | "port" | "pixel_threshold" => int_def(0),
        "wait_pixel_threshold" => int_def(8),
        "remember" | "verify_after_move" => opt(json!({"type": "boolean", "default": false})),
        "timeout" => num_def(10.0),
        "interval" => num_def(0.25),
        "stable_for" => num_def(0.5),
        "max_changed_ratio" => num_def(0.001),
        "region" | "detail_region" => opt(geometry_schema(&["x", "y", "width", "height"])),
        "points" => opt(json!({"type": "array", "items": geometry_schema(&["x", "y"])})),
        "keyboard_fields" => opt(json!({
            "type": "array",
            "description": "Keyboard lock or Windows guest IME fields to query.",
            "items": {"type": "string", "enum": ["caps_lock", "num_lock", "scroll_lock", "ime_mode", "character_width"]}
        })),
        _ => unreachable!("unknown schema field {name}"),
    }
}

pub fn tools() -> BTreeMap<String, Spec> {
    let mut out = BTreeMap::new();
    for (op, description, fields) in [
        (
            "connect",
            "Open a control connection or replace the named connection.",
            "session_id host port password profile url",
        ),
        (
            "sessions",
            "List session identities and cached status without waiting for a desktop.",
            "",
        ),
        (
            "profiles",
            "List endpoint bindings and credential sources.",
            "",
        ),
        (
            "diagnostics",
            "Inspect the running service and optional guest integration.",
            "",
        ),
        (
            "status",
            "Read current session status, keyboard LED indicators, and optional Windows guest IME state.",
            "session_id keyboard_fields",
        ),
        (
            "disconnect",
            "Release input and close the selected connection.",
            "session_id connection_id",
        ),
        (
            "screenshot",
            "Capture native pixels as PNG or JPEG. Use remember to retain a comparison image.",
            "session_id connection_id image_format quality region remember",
        ),
        (
            "inspect",
            "Read exact RGB values, inspect a cached frame, or compare against a reference.",
            "session_id connection_id region reference_id points detail_region zoom pixel_threshold frame_id",
        ),
        (
            "wait_for",
            "Sample a region until it changes, matches a reference, or stays stable.",
            "session_id connection_id condition reference_id region timeout interval stable_for wait_pixel_threshold max_changed_ratio image_format quality",
        ),
        (
            "move",
            "Move pointer to native desktop coordinates.",
            "session_id connection_id x y",
        ),
        (
            "click",
            "Click a native desktop point.",
            "session_id connection_id x y button count",
        ),
        (
            "click_if_matches",
            "Compare the target region to a remembered screenshot and click only if pixels match.",
            "session_id connection_id x y button reference_id_req region pixel_threshold verify_after_move",
        ),
        (
            "drag",
            "Drag between two native desktop points.",
            "session_id connection_id x1 y1 x2 y2 button",
        ),
        (
            "scroll",
            "Send wheel pulses at a native desktop point.",
            "session_id connection_id x y direction amount",
        ),
        (
            "keypress",
            "Press and release a key or chord.",
            "session_id connection_id key",
        ),
        (
            "key_down",
            "Hold a key or chord.",
            "session_id connection_id key",
        ),
        (
            "key_up",
            "Release a held key or chord.",
            "session_id connection_id key",
        ),
        (
            "mouse_down",
            "Position the pointer and hold the selected button.",
            "session_id connection_id x y button",
        ),
        (
            "mouse_up",
            "Release a held button at a native desktop point.",
            "session_id connection_id x y button",
        ),
        (
            "type_keys",
            "Type physical keys into the focused control. Use entry_mode=win-alt for IME-immune Windows ASCII over pure VNC, ime_mode with a Windows guest profile, or vnc_text for exact Unicode text.",
            "session_id connection_id text delay_ms entry_mode expect_caps_lock ime_mode",
        ),
        (
            "text",
            "Submit exact literal text using a negotiated UTF-8 clipboard or a bound guest helper (clipboard paste or Windows Unicode SendInput).",
            "session_id connection_id text method paste_key focus_x focus_y",
        ),
        (
            "clipboard_get",
            "Read the latest remote clipboard notification.",
            "session_id connection_id",
        ),
        (
            "clipboard_set",
            "Offer text to the remote clipboard.",
            "session_id connection_id text",
        ),
    ] {
        let mut props = Map::new();
        let mut required = Vec::new();
        for token in fields.split_whitespace() {
            let (schema, is_required) = field_schema(token);
            let key = match token {
                "reference_id_req" => "reference_id",
                "wait_pixel_threshold" => "pixel_threshold",
                other => other,
            };
            if is_required {
                required.push(key);
            }
            props.insert(key.into(), schema);
        }
        let mut schema = Map::new();
        schema.insert("type".into(), "object".into());
        schema.insert("properties".into(), Value::Object(props));
        if !required.is_empty() {
            schema.insert("required".into(), json!(required));
        }
        schema.insert("additionalProperties".into(), false.into());
        out.insert(
            format!("vnc_{op}"),
            Spec {
                description,
                schema,
            },
        );
    }
    out
}
