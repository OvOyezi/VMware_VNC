use crate::frame::Rect;
use anyhow::{Result, bail, ensure};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

pub type Args = Value;
pub trait Fields {
    fn string(&self, k: &str) -> Result<&str>;
    fn int(&self, k: &str) -> Result<i64>;
    fn number(&self, k: &str) -> Result<f64>;
    fn optional(&self, k: &str) -> Option<&str>;
    fn region(&self, k: &str) -> Result<Option<Rect>>;
}
impl Fields for Value {
    fn string(&self, k: &str) -> Result<&str> {
        self[k]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("{k} must be a string"))
    }
    fn int(&self, k: &str) -> Result<i64> {
        self[k]
            .as_i64()
            .ok_or_else(|| anyhow::anyhow!("{k} must be an integer"))
    }
    fn number(&self, k: &str) -> Result<f64> {
        self[k]
            .as_f64()
            .filter(|v| v.is_finite())
            .ok_or_else(|| anyhow::anyhow!("{k} must be a finite number"))
    }
    fn optional(&self, k: &str) -> Option<&str> {
        self[k].as_str()
    }
    fn region(&self, k: &str) -> Result<Option<Rect>> {
        if self[k].is_null() {
            Ok(None)
        } else {
            let r: Rect = serde_json::from_value(self[k].clone())?;
            ensure!(r.width > 0 && r.height > 0, "region has no pixels");
            Ok(Some(r))
        }
    }
}
#[derive(Clone)]
pub struct Spec {
    pub description: &'static str,
    pub schema: Value,
    defaults: Map<String, Value>,
}
fn geometry_schema(names: &[&str]) -> Value {
    let mut properties = Map::new();
    for &name in names {
        let (minimum, description) = match name {
            "width" | "height" => (1, "Size in pixels, at least 1."),
            _ => (0, "Native desktop coordinate, 0 or greater."),
        };
        properties.insert(
            name.into(),
            json!({"type":"integer","minimum":minimum,"description":description}),
        );
    }
    json!({"type":"object","properties":properties,"required":names})
}
fn field(name: &str) -> Value {
    let string = |d: &str| json!({"type":"string","default":d});
    let int = |n: i64| json!({"type":"integer","default":n});
    let number = |x: f64| json!({"type":"number","default":x});
    let choice = |v: &[&str], d: &str| json!({"type":"string","enum":v,"default":d});
    let maybe = |mut schema: Value| {
        schema["default"] = Value::Null;
        schema
    };
    match name {
        "text" | "key" | "direction" => json!({"type":"string"}),
        "x" | "y" | "x1" | "y1" | "x2" | "y2" => json!({"type":"integer"}),
        "host" | "url" | "password" | "profile" => string(""),
        "session_id" => string("default"),
        "button" => string("left"),
        "connection_id" => maybe(
            json!({"type":"string","description":"Use the ID returned by vnc_connect for this named session."}),
        ),
        "frame_id" | "reference_id" => maybe(json!({"type":"string"})),
        "focus_x" | "focus_y" => maybe(json!({"type":"integer"})),
        "expect_caps_lock" => maybe(json!({"type":"boolean"})),
        "entry_mode" => choice(&["direct", "richedit-hex", "gtk-hex"], "direct"),
        "method" => choice(&["auto", "clipboard", "guest"], "auto"),
        "paste_key" => choice(
            &["ctrl-v", "ctrl-shift-v", "shift-insert", "meta-v"],
            "ctrl-v",
        ),
        "image_format" => choice(&["jpeg", "png"], "png"),
        "condition" => choice(&["changed", "matches", "stable"], "stable"),
        "quality" => int(80),
        "zoom" => int(4),
        "count" | "amount" => int(1),
        "delay_ms" | "port" | "pixel_threshold" => int(0),
        "remember" => json!({"type":"boolean","default":false}),
        "seconds" => number(1.),
        "timeout" => number(10.),
        "interval" => number(0.25),
        "stable_for" => number(0.5),
        "max_changed_ratio" => number(0.001),
        "region" | "detail_region" => maybe(geometry_schema(&["x", "y", "width", "height"])),
        "points" => maybe(json!({"type":"array","items":geometry_schema(&["x", "y"])})),
        "keyboard_fields" => maybe(
            json!({"type":"array","minItems":1,"description":"Select at least one keyboard indicator.","items":{"type":"string","enum":["caps_lock","num_lock","scroll_lock","ime_name","ime_mode","character_width","composition"]}}),
        ),
        _ => unreachable!(),
    }
}
pub fn tools() -> BTreeMap<String, Spec> {
    let mut out = BTreeMap::new();
    for (op, description, fields) in [
        (
            "connect",
            "Open a control connection or replace the named connection. Inspect a screenshot before acting.",
            "host port password session_id profile url",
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
            "Read current session status and keyboard lock indicators.",
            "session_id",
        ),
        (
            "disconnect",
            "Release input and close the selected connection.",
            "",
        ),
        (
            "screenshot",
            "Capture native pixels as PNG or JPEG. Open the returned image or attachment before choosing coordinates. Use remember to retain a comparison image.",
            "image_format quality region remember",
        ),
        (
            "inspect",
            "Read exact RGB values or compare a reference. Request keyboard_fields in a separate call from pixel comparisons.",
            "region reference_id points detail_region zoom pixel_threshold frame_id keyboard_fields",
        ),
        (
            "wait_for",
            "Sample a region until it changes, matches a reference or stays stable.",
            "condition reference_id region timeout interval stable_for pixel_threshold max_changed_ratio image_format quality",
        ),
        (
            "wait",
            "Pause the current workflow for a bounded interval.",
            "seconds",
        ),
        (
            "wake",
            "Send pointer motion to a connected display and observe again.",
            "",
        ),
        ("move", "Move to native desktop coordinates.", "x y"),
        ("click", "Click a native desktop point.", "x y button count"),
        (
            "click_if_matches",
            "Compare the target region to a remembered screenshot before and after positioning the pointer. Only send a single click on an exact match. The region must contain the point. Check click_sent and observe the result.",
            "x y button reference_id region",
        ),
        (
            "drag",
            "Drag between two native desktop points.",
            "x1 y1 x2 y2 button",
        ),
        (
            "scroll",
            "Send wheel pulses at a native desktop point.",
            "x y direction amount",
        ),
        ("keypress", "Press and release a key or chord.", "key"),
        ("key_down", "Hold a key or complete chord.", "key"),
        ("key_up", "Release the matching held chord.", "key"),
        (
            "mouse_down",
            "Position the pointer and hold the selected button.",
            "x y button",
        ),
        (
            "mouse_up",
            "Release a held button at a native desktop point.",
            "x y button",
        ),
        (
            "type_keys",
            "Type physical keys into the focused control. Layout and IME can change the text; use vnc_text for literal characters.",
            "text delay_ms entry_mode expect_caps_lock",
        ),
        (
            "text",
            "Paste exact text using a negotiated clipboard or a bound guest helper.",
            "text method paste_key focus_x focus_y",
        ),
        (
            "type",
            "Paste exact text into the selected desktop.",
            "text delay_ms method paste_key focus_x focus_y",
        ),
        (
            "clipboard_get",
            "Read the latest remote clipboard notification.",
            "",
        ),
        (
            "clipboard_set",
            "Offer text to the remote clipboard.",
            "text",
        ),
    ] {
        let mut props = Map::new();
        let mut defaults = Map::new();
        let mut required = Vec::new();
        let target = if matches!(
            op,
            "connect" | "sessions" | "profiles" | "diagnostics" | "status"
        ) {
            ""
        } else {
            "session_id connection_id"
        };
        for k in fields.split_whitespace().chain(target.split_whitespace()) {
            let mut f = field(k);
            if op == "click_if_matches" && k == "reference_id" {
                f = json!({"type":"string"});
            }
            if op == "wait_for" && k == "pixel_threshold" {
                f["default"] = 8.into();
            }
            if op == "type" && k == "delay_ms" {
                f["minimum"] = 0.into();
                f["maximum"] = 0.into();
                f["description"] =
                    "Use 0 for clipboard paste. Use vnc_type_keys for delayed key input.".into();
            }
            if let Some(default) = f.get("default").cloned() {
                if default.is_null() {
                    f.as_object_mut().unwrap().remove("default");
                }
                defaults.insert(k.into(), default);
            } else {
                required.push(k);
            }
            props.insert(k.into(), f);
        }
        let mut schema = json!({"type":"object","properties":props});
        if !required.is_empty() {
            schema["required"] = json!(required);
        }
        if matches!(
            op,
            "type" | "type_keys" | "text" | "click" | "click_if_matches"
        ) {
            schema["additionalProperties"] = false.into();
        }
        out.insert(
            format!("vnc_{op}"),
            Spec {
                description,
                schema,
                defaults,
            },
        );
    }
    out
}
fn valid(v: &Value, s: &Value) -> bool {
    let ok = match s["type"].as_str() {
        Some("integer") => v.as_i64().is_some(),
        Some("number") => v.as_f64().is_some_and(f64::is_finite),
        Some("string") => v.is_string(),
        Some("boolean") => v.is_boolean(),
        Some("array") => v.as_array().is_some_and(|a| {
            a.len() >= s["minItems"].as_u64().unwrap_or(0) as usize
                && a.iter().all(|i| valid(i, &s["items"]))
        }),
        Some("object") => {
            v.is_object()
                && s["required"]
                    .as_array()
                    .is_none_or(|keys| keys.iter().all(|k| v.get(k.as_str().unwrap()).is_some()))
                && s["properties"].as_object().is_none_or(|p| {
                    p.iter()
                        .all(|(k, sub)| v.get(k).is_none_or(|i| valid(i, sub)))
                })
        }
        _ => false,
    };
    ok && s["enum"].as_array().is_none_or(|list| list.contains(v))
        && s["minimum"]
            .as_f64()
            .is_none_or(|n| v.as_f64().is_some_and(|x| x >= n))
        && s["maximum"]
            .as_f64()
            .is_none_or(|n| v.as_f64().is_some_and(|x| x <= n))
}
impl Spec {
    pub fn input_schema(&self) -> Map<String, Value> {
        // Several tool registries accept the shape but reject numeric and array-length bounds.
        fn omit_validation_bounds(schema: &mut Value) {
            let object = schema.as_object_mut().unwrap();
            object.remove("minimum");
            object.remove("maximum");
            object.remove("minItems");
            if let Some(fields) = object.get_mut("properties").and_then(Value::as_object_mut) {
                fields.values_mut().for_each(omit_validation_bounds);
            }
            if let Some(items) = object.get_mut("items") {
                omit_validation_bounds(items);
            }
        }
        let mut schema = self.schema.clone();
        omit_validation_bounds(&mut schema);
        match schema {
            Value::Object(input) => input,
            _ => unreachable!(),
        }
    }
    pub fn parse(&self, mut args: Value) -> Result<Args> {
        let obj = args
            .as_object_mut()
            .ok_or_else(|| anyhow::anyhow!("expected an argument object"))?;
        let props = self.schema["properties"].as_object().unwrap();
        if self.schema["additionalProperties"] == false {
            ensure!(
                obj.keys().all(|k| props.contains_key(k)),
                "unexpected tool argument"
            );
        }
        for (k, s) in props {
            match obj.get(k) {
                Some(Value::Null) if self.defaults.get(k) == Some(&Value::Null) => {}
                Some(v) => ensure!(valid(v, s), "invalid argument {k}"),
                None => {
                    if let Some(default) = self.defaults.get(k) {
                        obj.insert(k.clone(), default.clone());
                    } else {
                        bail!("missing required argument {k}")
                    }
                }
            }
        }
        Ok(args)
    }
}
