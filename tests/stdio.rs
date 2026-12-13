use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
};

#[test]
fn a_real_stdio_host_can_discover_and_call_the_service() {
    for (version, structured) in [
        ("2024-11-05", false),
        ("2025-03-26", false),
        ("2025-06-18", true),
        ("2025-11-25", true),
    ] {
        check_stdio(version, structured);
    }
}

fn check_stdio(version: &str, structured: bool) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_vmware-vnc"))
        .arg("mcp")
        .env("VNC_PROFILES_FILE", "")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut exchange = |request: Value, receive: bool| -> Value {
        writeln!(input, "{request}").unwrap();
        input.flush().unwrap();
        if !receive {
            return Value::Null;
        }
        let mut line = String::new();
        assert!(output.read_line(&mut line).unwrap() > 0);
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["id"], request["id"]);
        value
    };
    let hello = exchange(
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":version,"capabilities":{},"clientInfo":{"name":"stdio-test","version":"1"}}}),
        true,
    );
    assert_eq!(hello["result"]["serverInfo"]["name"], "vmware-vnc");
    assert_eq!(hello["result"]["protocolVersion"], version);
    exchange(
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        false,
    );
    let tools = exchange(
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
        true,
    );
    let names: std::collections::BTreeSet<_> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["name"].as_str().unwrap())
        .collect();
    assert_eq!(names.len(), 25);
    assert!(names.contains("vnc_click_if_matches"));
    assert!(names.contains("vnc_inspect") && names.contains("vnc_text"));
    let result = exchange(
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"vnc_status"}}),
        true,
    );
    let status: Value =
        serde_json::from_str(result["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(status["connected"], false);
    assert_eq!(
        result["result"].get("structuredContent"),
        structured.then_some(&status)
    );
    let failed = exchange(
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"vnc_click","arguments":{"x":"bad","y":3}}}),
        true,
    );
    assert_eq!(failed["result"]["isError"], true);
    assert!(
        failed["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("invalid argument x")
    );
    assert!(failed["result"].get("structuredContent").is_none());
    drop(input);
    assert!(child.wait().unwrap().success());
}

#[test]
fn portable_tool_schemas_preserve_server_validation_and_defaults() {
    fn check(schema: &Value) {
        assert!(schema["type"].is_string());
        if let Some(choices) = schema["enum"].as_array() {
            assert!(choices.iter().all(Value::is_string));
        }
        for key in schema.as_object().unwrap().keys() {
            assert!(
                matches!(
                    key.as_str(),
                    "type"
                        | "properties"
                        | "items"
                        | "required"
                        | "additionalProperties"
                        | "default"
                        | "description"
                        | "enum"
                ),
                "{key}"
            );
        }
        if let Some(children) = schema["properties"].as_object() {
            children.values().for_each(check);
        }
        if let Some(item) = schema.get("items") {
            check(item);
        }
    }
    let tools = vmware_vnc::api::tools();
    for spec in tools.values() {
        check(&Value::Object(spec.input_schema()));
    }
    let inspect = &tools["vnc_inspect"];
    let public = inspect.input_schema();
    let fields = &public["properties"];
    assert_eq!(
        fields["region"]["required"],
        json!(["x", "y", "width", "height"])
    );
    assert_eq!(
        fields["points"]["items"]["properties"]["x"]["type"],
        "integer"
    );
    assert!(fields["frame_id"].get("default").is_none());
    assert_eq!(
        inspect.parse(json!({})).unwrap(),
        inspect
            .parse(json!({"region":null,"points":null,"frame_id":null}))
            .unwrap()
    );
    for invalid in [
        json!({"region":{"x":0,"y":0,"width":0,"height":2}}),
        json!({"points":[{"x":-1,"y":0}]}),
        json!({"keyboard_fields":[]}),
        json!({"zoom":null}),
    ] {
        assert!(inspect.parse(invalid).is_err());
    }
    assert!(
        tools["vnc_text"]
            .parse(json!({"text":"abc","delay_ms":1}))
            .is_err()
    );
    assert_eq!(
        tools["vnc_text"]
            .parse(json!({"text":"abc","method":"guest-unicode"}))
            .unwrap()["method"],
        "guest-unicode"
    );
    assert_eq!(
        tools["vnc_type_keys"]
            .parse(json!({"text":"abc","entry_mode":"win-alt","ime_mode":"alphanumeric"}))
            .unwrap()["entry_mode"],
        "win-alt"
    );
    assert!(
        tools["vnc_type_keys"]
            .parse(json!({"text":"abc","ime_mode":"invalid"}))
            .is_err()
    );
    assert!(
        tools["vnc_click_if_matches"]
            .parse(json!({"x":1,"y":1,"reference_id":null}))
            .is_err()
    );
}

#[test]
fn public_cli_lists_profiles_and_rejects_invalid_text_routes() {
    let output = Command::new(env!("CARGO_BIN_EXE_vmware-vnc"))
        .args(["profiles"])
        .env("VNC_PROFILES_FILE", "")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!({"profiles":[]})
    );
    let reject = Command::new(env!("CARGO_BIN_EXE_vmware-vnc"))
        .args(["text", "abc", "--method", "keys"])
        .output()
        .unwrap();
    assert!(!reject.status.success() && reject.stdout.is_empty());
}
