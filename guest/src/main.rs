use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::path::PathBuf;

#[cfg(unix)]
mod desktop;
#[cfg(windows)]
mod windows;

fn run() -> Result<()> {
    let paths: Vec<PathBuf> = std::env::args_os().skip(1).map(Into::into).collect();
    ensure!(paths.len() == 2, "supply a request and a result path");
    ensure!(
        std::fs::metadata(&paths[0])?.len() <= 32 * 1024 * 1024,
        "request exceeds limit"
    );
    let request: Value = serde_json::from_slice(&std::fs::read(&paths[0])?)?;
    let text = request["text"].as_str().context("plain text is required")?;
    ensure!(!text.contains('\0'), "text contains NUL");
    #[cfg(windows)]
    let result = windows::prepare(text);
    #[cfg(unix)]
    let result = desktop::prepare(text, &request);
    use sha2::{Digest, Sha256};
    let reply = match &result {
        Ok(backend) => {
            json!({"token":request["token"],"verified":true,"backend":backend,"sha256":format!("{:x}",Sha256::digest(text.as_bytes()))})
        }
        Err(_) => json!({"token":request["token"],"verified":false}),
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
