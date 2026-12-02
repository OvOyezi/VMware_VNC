use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
};

#[test]
fn a_real_stdio_host_can_discover_and_call_the_service() {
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
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"stdio-test","version":"1"}}}),
        true,
    );
    assert_eq!(hello["result"]["serverInfo"]["name"], "vmware-vnc");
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
    assert_eq!(names.len(), 26);
    assert!(names.contains("vnc_click_if_matches"));
    assert!(names.contains("vnc_inspect") && names.contains("vnc_text"));
    let result = exchange(
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"vnc_status","arguments":{}}}),
        true,
    );
    let status: Value =
        serde_json::from_str(result["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(status["connected"], false);
    drop(input);
    assert!(child.wait().unwrap().success());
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
