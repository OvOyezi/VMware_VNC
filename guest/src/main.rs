// Prevent vmrun -interactive on Windows from flashing a console window and stealing focus.
#![cfg_attr(windows, windows_subsystem = "windows")]

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::path::PathBuf;

#[cfg(unix)]
mod desktop;
#[cfg(windows)]
mod windows;

fn execute(request: &Value) -> Result<Value> {
    let action = request["action"].as_str().unwrap_or("clipboard");
    match action {
        "clipboard" => {
            let text = request["text"].as_str().context("plain text is required")?;
            ensure!(!text.contains('\0'), "text contains NUL");
            #[cfg(windows)]
            let backend = windows::prepare(text)?;
            #[cfg(unix)]
            let backend = desktop::prepare(text, request)?;
            Ok(json!({ "backend": backend }))
        }
        "unicode" => {
            let text = request["text"].as_str().context("plain text is required")?;
            ensure!(!text.contains('\0'), "text contains NUL");
            #[cfg(windows)]
            {
                windows::inject_unicode(text)
            }
            #[cfg(unix)]
            {
                let _ = text;
                bail!("guest Unicode injection requires a Windows guest")
            }
        }
        "ime_query" => {
            #[cfg(windows)]
            {
                windows::query_ime()
            }
            #[cfg(unix)]
            {
                bail!("guest IME inspection requires a Windows guest")
            }
        }
        "ime_set" => {
            let mode = request["mode"].as_str().context("IME mode is required")?;
            #[cfg(windows)]
            {
                windows::set_ime(mode)
            }
            #[cfg(unix)]
            {
                let _ = mode;
                bail!("guest IME control requires a Windows guest")
            }
        }
        _ => bail!("unknown guest helper action"),
    }
}

fn run() -> Result<()> {
    let paths: Vec<PathBuf> = std::env::args_os().skip(1).map(Into::into).collect();
    ensure!(paths.len() == 2, "supply a request and a result path");
    ensure!(
        std::fs::metadata(&paths[0])?.len() <= 32 * 1024 * 1024,
        "request exceeds limit"
    );
    let request: Value = serde_json::from_slice(&std::fs::read(&paths[0])?)?;
    let request_removed = std::fs::remove_file(&paths[0]).is_ok();
    let result = execute(&request);
    let reply = match &result {
        Ok(data) => {
            let mut body = json!({
                "token": request["token"],
                "verified": true,
                "request_removed": request_removed
            });
            if let Some(fields) = data.as_object() {
                body.as_object_mut().unwrap().extend(fields.clone());
            }
            body
        }
        Err(error) => {
            json!({
                "token": request["token"],
                "verified": false,
                "request_removed": request_removed,
                "error": format!("{error:#}")
            })
        }
    };
    std::fs::write(&paths[1], serde_json::to_vec(&reply)?)?;
    result.map(|_| ())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("{e:#}");
        std::process::exit(1);
    }
}
