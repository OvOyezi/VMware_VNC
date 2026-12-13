mod artifacts;
mod password;

use crate::{
    api::Fields,
    config::{Config, seconds},
    mcp,
    picture::Reply,
    service::Service,
};
use anyhow::{Result, ensure};
use clap::{Arg, ArgAction, ArgMatches, Command, value_parser};
use serde_json::{Value, json};
use std::path::Path;
use tokio_util::sync::CancellationToken;

fn option(name: &'static str) -> Arg {
    Arg::new(name).long(name)
}
fn integer(name: &'static str) -> Arg {
    option(name).value_parser(value_parser!(i64))
}
fn float(name: &'static str) -> Arg {
    option(name).value_parser(value_parser!(f64))
}
fn position(name: &'static str) -> Arg {
    Arg::new(name).required(true)
}
fn coord(name: &'static str) -> Arg {
    position(name).value_parser(value_parser!(i64))
}
fn region(name: &'static str) -> Arg {
    integer(name)
        .num_args(4)
        .value_names(["X", "Y", "WIDTH", "HEIGHT"])
}
fn choice(name: &'static str, items: &'static [&'static str]) -> Arg {
    option(name).value_parser(clap::builder::PossibleValuesParser::new(
        items.iter().copied(),
    ))
}
fn connection(name: &'static str) -> Command {
    Command::new(name)
        .arg(option("host"))
        .arg(option("port").value_parser(value_parser!(u16).range(1..)))
        .arg(option("url").conflicts_with_all(["host", "port", "profile"]))
        .arg(option("password-env"))
        .arg(option("ask-password").action(ArgAction::SetTrue))
        .arg(float("timeout"))
        .arg(float("action-timeout"))
        .arg(choice("screenshot-mode", &["auto", "refresh", "fresh"]))
        .arg(choice(
            "encoding",
            &["auto", "raw", "hextile", "tight", "zrle"],
        ))
        .arg(option("profile"))
        .arg(option("profiles-file"))
        .arg(option("tls-ca-file"))
}
pub fn parser() -> Command {
    let mut root = Command::new("vmware-vnc")
        .version(env!("CARGO_PKG_VERSION"))
        .about("Observe and operate an RFB desktop")
        .subcommand_required(true)
        .arg_required_else_help(true);
    for (name, about) in [
        ("mcp", "Serve MCP over stdin and stdout"),
        (
            "doctor",
            "Report the runtime and available guest integration",
        ),
    ] {
        root = root.subcommand(Command::new(name).about(about));
    }
    root = root.subcommand(
        Command::new("profiles")
            .about("List endpoint profiles")
            .arg(option("profiles-file")),
    );
    for name in [
        "connect",
        "status",
        "screenshot",
        "inspect",
        "click",
        "click-if-matches",
        "move",
        "wake",
        "drag",
        "scroll",
        "keypress",
        "type-keys",
        "text",
        "clipboard-get",
        "clipboard-set",
        "wait",
        "wait-for",
    ] {
        let c = connection(name);
        let c = match name {
            "screenshot" => c
                .arg(option("output"))
                .arg(choice("format", &["png", "jpeg"]))
                .arg(integer("quality"))
                .arg(region("region")),
            "inspect" => {
                c.arg(option("reference-file"))
                    .arg(region("region"))
                    .arg(integer("point").num_args(2).action(ArgAction::Append))
                    .arg(region("detail-region"))
                    .arg(integer("zoom"))
                    .arg(integer("pixel-threshold"))
                    .arg(
                        choice(
                            "keyboard-field",
                            &[
                                "caps_lock",
                                "num_lock",
                                "scroll_lock",
                                "ime_name",
                                "ime_mode",
                                "character_width",
                                "composition",
                            ],
                        )
                        .action(ArgAction::Append),
                    )
                    .arg(option("output-dir"))
                    .arg(option("unique").action(ArgAction::SetTrue).help(
                        "Publish this inspection in its own frame directory under --output-dir",
                    ))
            }
            "click" => c
                .arg(coord("x"))
                .arg(coord("y"))
                .arg(choice("button", &["left", "middle", "right"]))
                .arg(integer("count")),
            "click-if-matches" => c
                .arg(coord("x"))
                .arg(coord("y"))
                .arg(choice("button", &["left", "middle", "right"]))
                .arg(option("reference-file").required(true))
                .arg(region("region")),
            "move" => c.arg(coord("x")).arg(coord("y")),
            "drag" => c
                .arg(coord("x1"))
                .arg(coord("y1"))
                .arg(coord("x2"))
                .arg(coord("y2"))
                .arg(choice("button", &["left", "middle", "right"])),
            "scroll" => c
                .arg(coord("x"))
                .arg(coord("y"))
                .arg(position("direction").value_parser(["up", "down", "left", "right"]))
                .arg(integer("amount")),
            "keypress" => c.arg(position("key")),
            "type-keys" => c
                .arg(position("text"))
                .arg(integer("delay-ms"))
                .arg(choice(
                    "entry-mode",
                    &["direct", "win-alt", "richedit-hex", "gtk-hex"],
                ))
                .arg(choice("expect-caps-lock", &["on", "off"]))
                .arg(choice("ime-mode", &["alphanumeric", "native"])),
            "text" => c
                .arg(Arg::new("text").required_unless_present("text-file"))
                .arg(option("text-file").conflicts_with("text"))
                .arg(choice(
                    "method",
                    &["auto", "clipboard", "guest", "guest-unicode"],
                ))
                .arg(choice(
                    "paste-key",
                    &["ctrl-v", "ctrl-shift-v", "shift-insert", "meta-v"],
                ))
                .arg(integer("focus").num_args(2)),
            "clipboard-set" => c.arg(position("text")),
            "wait" => c.arg(Arg::new("seconds").value_parser(value_parser!(f64))),
            "wait-for" => c
                .arg(choice("condition", &["stable", "matches", "changed"]))
                .arg(option("reference-file"))
                .arg(region("region"))
                .arg(float("wait-timeout"))
                .arg(float("interval"))
                .arg(float("stable-for"))
                .arg(integer("pixel-threshold"))
                .arg(float("max-changed-ratio"))
                .arg(choice("format", &["png", "jpeg"]))
                .arg(integer("quality"))
                .arg(option("output")),
            _ => c,
        };
        root = root.subcommand(c);
    }
    root
}
fn string<'a>(m: &'a ArgMatches, key: &str) -> Option<&'a str> {
    m.try_get_one::<String>(key)
        .ok()
        .flatten()
        .map(String::as_str)
}
fn whole(m: &ArgMatches, key: &str) -> Option<i64> {
    m.try_get_one::<i64>(key).ok().flatten().copied()
}
fn real(m: &ArgMatches, key: &str) -> Option<f64> {
    m.try_get_one::<f64>(key).ok().flatten().copied()
}
fn coords(m: &ArgMatches, key: &str) -> Vec<i64> {
    m.try_get_many::<i64>(key)
        .ok()
        .flatten()
        .into_iter()
        .flatten()
        .copied()
        .collect()
}
fn args(m: &ArgMatches) -> Result<Value> {
    let mut v = json!({});
    for key in [
        "button",
        "condition",
        "direction",
        "key",
        "text",
        "entry-mode",
        "ime-mode",
        "method",
        "paste-key",
    ] {
        if let Some(s) = string(m, key) {
            v[key.replace('-', "_")] = s.into();
        }
    }
    if let Some(format) = artifacts::format(string(m, "format"), string(m, "output"))? {
        v["image_format"] = format.into();
    }
    for key in [
        "x",
        "y",
        "x1",
        "y1",
        "x2",
        "y2",
        "count",
        "amount",
        "delay-ms",
        "zoom",
        "pixel-threshold",
        "quality",
    ] {
        if let Some(n) = whole(m, key) {
            v[key.replace('-', "_")] = n.into();
        }
    }
    for key in [
        "seconds",
        "interval",
        "stable-for",
        "max-changed-ratio",
        "wait-timeout",
    ] {
        if let Some(n) = real(m, key) {
            let target = if key == "wait-timeout" {
                "timeout".into()
            } else {
                key.replace('-', "_")
            };
            v[target] = n.into();
        }
    }
    for k in ["region", "detail-region"] {
        let r = coords(m, k);
        if r.len() == 4 {
            v[k.replace('-', "_")] = json!({"x":r[0],"y":r[1],"width":r[2],"height":r[3]});
        }
    }
    let xy = coords(m, "focus");
    if xy.len() == 2 {
        v["focus_x"] = xy[0].into();
        v["focus_y"] = xy[1].into();
    }
    let points = coords(m, "point");
    if !points.is_empty() {
        v["points"] = json!(
            points
                .chunks_exact(2)
                .map(|p| json!({"x":p[0],"y":p[1]}))
                .collect::<Vec<_>>()
        );
    }
    if let Ok(Some(fields)) = m.try_get_many::<String>("keyboard-field") {
        v["keyboard_fields"] = json!(fields.collect::<Vec<_>>());
    }
    if let Some(lock) = string(m, "expect-caps-lock") {
        v["expect_caps_lock"] = (lock == "on").into();
    }
    if let Some(path) = string(m, "text-file") {
        ensure!(
            std::fs::metadata(path)?.len() <= 1024 * 1024,
            "text file exceeds size limit"
        );
        v["text"] = std::fs::read_to_string(path)?
            .trim_start_matches('\u{feff}')
            .into();
    }
    Ok(v)
}
fn config(m: &ArgMatches) -> Result<Config> {
    let mut c = Config::read()?;
    if let Some(s) = string(m, "profiles-file") {
        c.profiles = if s.is_empty() { None } else { Some(s.into()) };
    }
    if let Some(s) = string(m, "tls-ca-file") {
        c.ca = Some(s.into());
    }
    if let Some(s) = string(m, "screenshot-mode") {
        c.mode = s.into();
    }
    if let Some(s) = string(m, "encoding") {
        c.encoding = s.into();
    }
    if let Some(s) = string(m, "password-env") {
        c.password_env = s.into();
    }
    if let Some(n) = real(m, "timeout") {
        c.timeout = seconds(n, 0.001, 60.)?;
    }
    if let Some(n) = real(m, "action-timeout") {
        c.budget = seconds(n, 0.001, 60.)?;
    }
    c.validate()?;
    Ok(c)
}
async fn call(engine: &Service, tool: &str, v: Value) -> Result<Reply> {
    engine
        .call(&format!("vnc_{tool}"), v, CancellationToken::new())
        .await
}
async fn command(engine: &Service, op: &str, m: &ArgMatches) -> Result<(Value, u8)> {
    match op {
        "doctor" => return Ok((engine.diagnostics(), 0)),
        "profiles" => return Ok((call(engine, "profiles", json!({})).await?.data, 0)),
        _ => {}
    }
    let mut a = args(m)?;
    if op == "inspect" {
        if a["keyboard_fields"].is_null() && string(m, "output-dir").is_none() {
            parser()
                .error(
                    clap::error::ErrorKind::MissingRequiredArgument,
                    "pixel inspection requires --output-dir",
                )
                .exit();
        }
        if !a["keyboard_fields"].is_null()
            && (string(m, "reference-file").is_some()
                || !a["detail_region"].is_null()
                || !a["points"].is_null()
                || whole(m, "zoom").is_some_and(|v| v != 4)
                || whole(m, "pixel-threshold").is_some_and(|v| v != 0))
        {
            parser()
                .error(
                    clap::error::ErrorKind::ArgumentConflict,
                    "keyboard inspection cannot be combined with pixel comparisons",
                )
                .exit();
        }
    }
    ensure!(
        op != "wait-for" || a["condition"] != "matches" || string(m, "reference-file").is_some(),
        "matches requires --reference-file"
    );
    let pw = if m.get_flag("ask-password") {
        password::prompt()?
    } else {
        zeroize::Zeroizing::default()
    };
    let target = json!({
        "host": string(m, "host").unwrap_or(""),
        "port": m.get_one::<u16>("port").copied().unwrap_or(0),
        "url": string(m, "url").unwrap_or(""),
        "profile": string(m, "profile").unwrap_or("")
    });
    let connect = engine
        .call_with_auth(
            "vnc_connect",
            target,
            CancellationToken::new(),
            crate::auth::VncAuth::from_password(pw),
        )
        .await?;
    if matches!(op, "status" | "connect") {
        return Ok((connect.data, 0));
    }
    if let Some(file) = string(m, "reference-file") {
        let key = engine
            .reference_file("default", Path::new(file), a.region("region")?)
            .await?;
        a["reference_id"] = key.into();
    } else if op == "wait-for" && a["condition"] == "changed" {
        if let Some(key) = engine
            .remember_initial("default", a.region("region")?)
            .await?
        {
            a["reference_id"] = key.into();
        } else {
            let r = call(
                engine,
                "screenshot",
                json!({"remember":true,"region":a["region"]}),
            )
            .await?;
            a["reference_id"] = r.data["reference_id"].clone();
        }
    }
    let key = op.replace('-', "_");
    let mut reply = if matches!(op, "screenshot" | "inspect") {
        match engine
            .call_initial_read(&format!("vnc_{key}"), a.clone())
            .await?
        {
            Some(reply) => reply,
            None => call(engine, &key, a).await?,
        }
    } else {
        call(engine, &key, a).await?
    };
    if let Some(obj) = reply.data.as_object_mut() {
        obj.remove("session_id");
        if op != "wait-for" && op != "screenshot" {
            obj.remove("connection_id");
        }
    }
    if matches!(op, "screenshot" | "wait-for") {
        artifacts::save_image(&mut reply, op, string(m, "output"))?;
    } else if op == "inspect" {
        let dir = Path::new(string(m, "output-dir").unwrap_or("vnc-inspection"));
        artifacts::save_inspection(&mut reply, dir, m.get_flag("unique"))?;
    }
    let status = if (op == "wait-for" && reply.data["timed_out"] == true)
        || (op == "click-if-matches" && reply.data["click_sent"] == false)
    {
        3
    } else {
        0
    };
    Ok((reply.data, status))
}
pub async fn run() -> Result<u8> {
    run_parsed(parser().get_matches()).await
}

pub async fn run_parsed(parsed: ArgMatches) -> Result<u8> {
    let (name, m) = parsed.subcommand().unwrap();
    let engine = Service::new(config(m)?);
    if name == "mcp" {
        Service::start_reaper(&engine);
        mcp::serve(engine).await?;
        return Ok(0);
    }
    let result = command(&engine, name, m).await;
    engine.shutdown().await?;
    let (data, code) = result?;
    println!("{}", serde_json::to_string_pretty(&data)?);
    Ok(code)
}
