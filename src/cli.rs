mod artifacts;
mod password;

use crate::{
    auth::VncAuth,
    config::{self, Config, MAX_DURATION_SECS, seconds},
    frame::Rect,
    guest,
    input::{EntryMode, MouseButton, ScrollDirection},
    mcp,
    picture::{ImageFormat, Point, Reply},
    service::{self, Service},
    session::{
        ClickIfMatchesParams, Desktop, ImeMode, InspectParams, KeyboardField, PasteKey,
        ScreenshotParams, TextMethod, TextParams, TypeKeysParams, WaitCondition, WaitParams,
        WaitTracker,
    },
};
use anyhow::{Context, Result, bail, ensure};
use clap::{Arg, ArgAction, ArgMatches, Command, value_parser};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path};

fn option(name: &'static str) -> Arg {
    Arg::new(name).long(name)
}
fn uint(name: &'static str) -> Arg {
    option(name).value_parser(value_parser!(u32))
}
fn float(name: &'static str) -> Arg {
    option(name).value_parser(value_parser!(f64))
}
fn position(name: &'static str) -> Arg {
    Arg::new(name).required(true)
}
fn coord(name: &'static str) -> Arg {
    position(name).value_parser(value_parser!(u32))
}
fn region_arg(name: &'static str) -> Arg {
    uint(name)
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
        "drag",
        "scroll",
        "keypress",
        "type-keys",
        "text",
        "clipboard-get",
        "clipboard-set",
        "wait-for",
    ] {
        let c = connection(name);
        let c = match name {
            "status" => c.arg(
                choice(
                    "keyboard-field",
                    &[
                        "caps_lock",
                        "num_lock",
                        "scroll_lock",
                        "ime_mode",
                        "character_width",
                    ],
                )
                .action(ArgAction::Append),
            ),
            "screenshot" => c
                .arg(option("output"))
                .arg(choice("format", &["png", "jpeg"]))
                .arg(option("quality").value_parser(value_parser!(u8)))
                .arg(region_arg("region")),
            "inspect" => {
                c.arg(option("reference-file"))
                    .arg(region_arg("region"))
                    .arg(uint("point").num_args(2).action(ArgAction::Append))
                    .arg(region_arg("detail-region"))
                    .arg(uint("zoom"))
                    .arg(option("pixel-threshold").value_parser(value_parser!(u8)))
                    .arg(option("output-dir").required(true))
                    .arg(option("unique").action(ArgAction::SetTrue).help(
                        "Publish this inspection in its own frame directory under --output-dir",
                    ))
            }
            "click" => c
                .arg(coord("x"))
                .arg(coord("y"))
                .arg(choice("button", &["left", "middle", "right"]))
                .arg(uint("count")),
            "click-if-matches" => c
                .arg(coord("x"))
                .arg(coord("y"))
                .arg(choice("button", &["left", "middle", "right"]))
                .arg(option("reference-file").required(true))
                .arg(region_arg("region"))
                .arg(option("pixel-threshold").value_parser(value_parser!(u8)))
                .arg(option("verify-after-move").action(ArgAction::SetTrue)),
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
                .arg(uint("amount")),
            "keypress" => c.arg(position("key")),
            "type-keys" => c
                .arg(position("text"))
                .arg(option("delay-ms").value_parser(value_parser!(u64)))
                .arg(choice("entry-mode", &["direct", "win-alt"]))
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
                .arg(uint("focus").num_args(2)),
            "clipboard-set" => c.arg(position("text")),
            "wait-for" => c
                .arg(choice("condition", &["stable", "matches", "changed"]))
                .arg(option("reference-file"))
                .arg(region_arg("region"))
                .arg(float("wait-timeout"))
                .arg(float("interval"))
                .arg(float("stable-for"))
                .arg(option("pixel-threshold").value_parser(value_parser!(u8)))
                .arg(float("max-changed-ratio"))
                .arg(choice("format", &["png", "jpeg"]))
                .arg(option("quality").value_parser(value_parser!(u8)))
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
fn u32_arg(m: &ArgMatches, key: &str) -> Option<u32> {
    m.try_get_one::<u32>(key).ok().flatten().copied()
}
fn u8_arg(m: &ArgMatches, key: &str) -> Option<u8> {
    m.try_get_one::<u8>(key).ok().flatten().copied()
}
fn real(m: &ArgMatches, key: &str) -> Option<f64> {
    m.try_get_one::<f64>(key).ok().flatten().copied()
}
fn u32_list(m: &ArgMatches, key: &str) -> Vec<u32> {
    m.try_get_many::<u32>(key)
        .ok()
        .flatten()
        .into_iter()
        .flatten()
        .copied()
        .collect()
}

fn parse_rect(m: &ArgMatches, key: &str) -> Result<Option<Rect>> {
    let vals = u32_list(m, key);
    if vals.len() == 4 {
        ensure!(vals[2] > 0 && vals[3] > 0, "region has no pixels");
        Ok(Some(Rect::new(vals[0], vals[1], vals[2], vals[3])))
    } else {
        Ok(None)
    }
}

fn parse_button(m: &ArgMatches) -> MouseButton {
    match string(m, "button").unwrap_or("left") {
        "middle" => MouseButton::Middle,
        "right" => MouseButton::Right,
        _ => MouseButton::Left,
    }
}

fn parse_format(m: &ArgMatches) -> Result<ImageFormat> {
    match artifacts::format(string(m, "format"), string(m, "output"))?.unwrap_or("png") {
        "jpeg" => Ok(ImageFormat::Jpeg),
        _ => Ok(ImageFormat::Png),
    }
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
        c.timeout = seconds(n, 0.001, MAX_DURATION_SECS)?;
    }
    if let Some(n) = real(m, "action-timeout") {
        c.budget = seconds(n, 0.001, MAX_DURATION_SECS)?;
    }
    c.validate()?;
    Ok(c)
}

async fn wait_for_cli(desktop: &mut Desktop, cfg: &Config, params: &WaitParams) -> Result<Reply> {
    let mut tracker = WaitTracker::new(params)?;
    if let Some(key) = params.reference_id.as_deref() {
        tracker.anchor = Some(desktop.reference(key)?.clone());
    }
    let target_region = params
        .region
        .or_else(|| tracker.anchor.as_ref().map(|s| s.bounds));
    while !tracker.expired() {
        let remaining = tracker.remaining(cfg.budget);
        let sampled =
            match tokio::time::timeout(remaining, desktop.capture(target_region, cfg)).await {
                Ok(res) => res?,
                Err(_) => break,
            };
        if tracker.record(sampled).await? {
            break;
        }
        tokio::time::sleep(tracker.next_sleep()).await;
    }
    tracker.finish().await
}

async fn run_desktop_command(cfg: &Config, op: &str, m: &ArgMatches) -> Result<(Value, u8)> {
    let wait_condition = if op == "wait-for" {
        match string(m, "condition").unwrap_or("stable") {
            "changed" => WaitCondition::Changed,
            "matches" => WaitCondition::Matches,
            _ => WaitCondition::Stable,
        }
    } else {
        WaitCondition::Stable
    };
    ensure!(
        op != "wait-for"
            || wait_condition != WaitCondition::Matches
            || string(m, "reference-file").is_some(),
        "matches requires --reference-file"
    );

    let profiles = if cfg.profiles.is_some() {
        config::profiles(cfg.profiles.as_deref())?
    } else {
        BTreeMap::new()
    };
    let (endpoint, profile) = config::resolve_target(
        cfg,
        &profiles,
        string(m, "host").unwrap_or(""),
        m.get_one::<u16>("port").copied().unwrap_or(0),
        string(m, "url").unwrap_or(""),
        string(m, "profile").unwrap_or(""),
    )?;
    let pw = if m.get_flag("ask-password") {
        password::prompt()?
    } else {
        std::env::var(&cfg.password_env).unwrap_or_default()
    };
    let auth = VncAuth::from_password(&pw);

    let kb_fields: Option<Vec<KeyboardField>> = m
        .try_get_many::<String>("keyboard-field")
        .ok()
        .flatten()
        .map(|iter| {
            iter.map(|s| match s.as_str() {
                "caps_lock" => KeyboardField::CapsLock,
                "num_lock" => KeyboardField::NumLock,
                "scroll_lock" => KeyboardField::ScrollLock,
                "ime_mode" => KeyboardField::ImeMode,
                "character_width" => KeyboardField::CharacterWidth,
                _ => unreachable!(),
            })
            .collect()
        });
    let needs_leds = kb_fields.as_ref().is_some_and(|list| {
        list.iter().any(|f| {
            matches!(
                f,
                KeyboardField::CapsLock | KeyboardField::NumLock | KeyboardField::ScrollLock
            )
        })
    }) || (op == "type-keys"
        && (string(m, "entry-mode") == Some("win-alt") || string(m, "expect-caps-lock").is_some()));

    let fetch_initial_frame = matches!(op, "screenshot" | "inspect")
        || (op == "wait-for"
            && wait_condition == WaitCondition::Changed
            && string(m, "reference-file").is_none())
        || needs_leds;

    let mut desktop = Desktop::connect(cfg, endpoint, auth, profile, fetch_initial_frame).await?;

    let outcome = execute_cli_op(&mut desktop, cfg, op, m, wait_condition, kb_fields).await;
    desktop.close().await;
    outcome
}

async fn execute_cli_op(
    desktop: &mut Desktop,
    cfg: &Config,
    op: &str,
    m: &ArgMatches,
    wait_condition: WaitCondition,
    kb_fields: Option<Vec<KeyboardField>>,
) -> Result<(Value, u8)> {
    match op {
        "connect" => Ok((desktop.cached_status(cfg), 0)),
        "status" => Ok((desktop.status(cfg, kb_fields.as_deref()).await?, 0)),
        "screenshot" => {
            let params = ScreenshotParams {
                image_format: parse_format(m)?,
                quality: u8_arg(m, "quality").unwrap_or(80),
                region: parse_rect(m, "region")?,
                remember: false,
            };
            let mut reply = desktop.screenshot(&params, cfg, true).await?;
            artifacts::save_image(&mut reply, op, string(m, "output"))?;
            Ok((reply.data, 0))
        }
        "inspect" => {
            let region = parse_rect(m, "region")?;
            let reference_id = string(m, "reference-file")
                .map(|file| desktop.set_external_reference(Path::new(file), region))
                .transpose()?;
            let points = u32_list(m, "point")
                .chunks_exact(2)
                .map(|p| Point { x: p[0], y: p[1] })
                .collect();
            let params = InspectParams {
                region,
                reference_id,
                points,
                detail_region: parse_rect(m, "detail-region")?,
                zoom: u32_arg(m, "zoom").unwrap_or(4),
                pixel_threshold: u8_arg(m, "pixel-threshold").unwrap_or(0),
                frame_id: None,
            };
            let mut reply = desktop.inspect(&params, cfg, true).await?;
            let dir = Path::new(string(m, "output-dir").context("missing --output-dir")?);
            artifacts::save_inspection(&mut reply, dir, m.get_flag("unique"))?;
            Ok((reply.data, 0))
        }
        "click-if-matches" => {
            let region = parse_rect(m, "region")?;
            let ref_file = string(m, "reference-file").context("missing --reference-file")?;
            let reference_id = desktop.set_external_reference(Path::new(ref_file), region)?;
            let params = ClickIfMatchesParams {
                x: *m.get_one::<u32>("x").unwrap(),
                y: *m.get_one::<u32>("y").unwrap(),
                button: parse_button(m),
                reference_id,
                region,
                pixel_threshold: u8_arg(m, "pixel-threshold").unwrap_or(0),
                verify_after_move: m.get_flag("verify-after-move"),
            };
            let reply = desktop.click_if_matches(&params, cfg).await?;
            let code = if reply.data["click_sent"] == false {
                3
            } else {
                0
            };
            Ok((reply.data, code))
        }
        "wait-for" => {
            let region = parse_rect(m, "region")?;
            let reference_id = if let Some(file) = string(m, "reference-file") {
                Some(desktop.set_external_reference(Path::new(file), region)?)
            } else if wait_condition == WaitCondition::Changed {
                let shot = match desktop.initial_shot(region)? {
                    Some(s) => s,
                    None => desktop.capture(region, cfg).await?,
                };
                Some(desktop.remember_shot(shot))
            } else {
                None
            };
            let params = WaitParams {
                condition: wait_condition,
                reference_id,
                region,
                timeout_secs: real(m, "wait-timeout").unwrap_or(10.0),
                interval_secs: real(m, "interval").unwrap_or(0.25),
                stable_secs: real(m, "stable-for").unwrap_or(0.5),
                pixel_threshold: u8_arg(m, "pixel-threshold").unwrap_or(8),
                max_changed_ratio: real(m, "max-changed-ratio").unwrap_or(0.001),
                image_format: parse_format(m)?,
                quality: u8_arg(m, "quality").unwrap_or(80),
            };
            let mut reply = wait_for_cli(desktop, cfg, &params).await?;
            artifacts::save_image(&mut reply, op, string(m, "output"))?;
            let code = if reply.data["timed_out"] == true {
                3
            } else {
                0
            };
            Ok((reply.data, code))
        }
        "move" => Ok((
            desktop
                .move_to(
                    *m.get_one::<u32>("x").unwrap(),
                    *m.get_one::<u32>("y").unwrap(),
                )
                .await?,
            0,
        )),
        "click" => Ok((
            desktop
                .click(
                    *m.get_one::<u32>("x").unwrap(),
                    *m.get_one::<u32>("y").unwrap(),
                    parse_button(m),
                    u32_arg(m, "count").unwrap_or(1),
                    cfg,
                )
                .await?,
            0,
        )),
        "drag" => Ok((
            desktop
                .drag(
                    *m.get_one::<u32>("x1").unwrap(),
                    *m.get_one::<u32>("y1").unwrap(),
                    *m.get_one::<u32>("x2").unwrap(),
                    *m.get_one::<u32>("y2").unwrap(),
                    parse_button(m),
                    cfg,
                )
                .await?,
            0,
        )),
        "scroll" => {
            let direction = match string(m, "direction").unwrap() {
                "up" => ScrollDirection::Up,
                "down" => ScrollDirection::Down,
                "left" => ScrollDirection::Left,
                _ => ScrollDirection::Right,
            };
            Ok((
                desktop
                    .scroll(
                        *m.get_one::<u32>("x").unwrap(),
                        *m.get_one::<u32>("y").unwrap(),
                        direction,
                        u32_arg(m, "amount").unwrap_or(1),
                        cfg,
                    )
                    .await?,
                0,
            ))
        }
        "keypress" => Ok((desktop.keypress(string(m, "key").unwrap()).await?, 0)),
        "type-keys" => {
            let params = TypeKeysParams {
                text: string(m, "text").unwrap().to_owned(),
                delay_ms: m
                    .try_get_one::<u64>("delay-ms")
                    .ok()
                    .flatten()
                    .copied()
                    .unwrap_or(0),
                entry_mode: match string(m, "entry-mode").unwrap_or("direct") {
                    "win-alt" => EntryMode::WinAlt,
                    _ => EntryMode::Direct,
                },
                expect_caps_lock: string(m, "expect-caps-lock").map(|s| s == "on"),
                ime_mode: string(m, "ime-mode").map(|s| match s {
                    "native" => ImeMode::Native,
                    _ => ImeMode::Alphanumeric,
                }),
            };
            Ok((desktop.type_keys(&params, cfg).await?, 0))
        }
        "text" => {
            let text = if let Some(path) = string(m, "text-file") {
                ensure!(
                    std::fs::metadata(path)?.len() <= 1024 * 1024,
                    "text file exceeds size limit"
                );
                std::fs::read_to_string(path)?
                    .trim_start_matches('\u{feff}')
                    .to_owned()
            } else {
                string(m, "text").unwrap().to_owned()
            };
            let focus_vals = u32_list(m, "focus");
            let focus = (focus_vals.len() == 2).then(|| (focus_vals[0], focus_vals[1]));
            let params = TextParams {
                text,
                method: match string(m, "method").unwrap_or("auto") {
                    "clipboard" => TextMethod::Clipboard,
                    "guest" => TextMethod::Guest,
                    "guest-unicode" => TextMethod::GuestUnicode,
                    _ => TextMethod::Auto,
                },
                paste_key: match string(m, "paste-key").unwrap_or("ctrl-v") {
                    "ctrl-shift-v" => PasteKey::CtrlShiftV,
                    "shift-insert" => PasteKey::ShiftInsert,
                    "meta-v" => PasteKey::MetaV,
                    _ => PasteKey::CtrlV,
                },
                focus,
            };
            Ok((desktop.text(&params, cfg).await?, 0))
        }
        "clipboard-get" => Ok((desktop.clipboard_get()?, 0)),
        "clipboard-set" => Ok((desktop.clipboard_set(string(m, "text").unwrap()).await?, 0)),
        other => bail!("unknown command {other}"),
    }
}

pub async fn run_parsed(parsed: ArgMatches) -> Result<u8> {
    let (name, m) = parsed.subcommand().unwrap();
    let cfg = config(m)?;
    if name == "mcp" {
        let engine = Service::new(cfg);
        Service::start_reaper(&engine);
        mcp::serve(engine).await?;
        return Ok(0);
    }
    let (data, code) = match name {
        "doctor" => (service::diagnostics_report(&cfg, None, 0, 0), 0),
        "profiles" => {
            let loaded = config::profiles(cfg.profiles.as_deref())?;
            (
                json!({
                    "profiles": loaded.iter().map(|(n, p)| guest::public(n, p)).collect::<Vec<_>>()
                }),
                0,
            )
        }
        _ => run_desktop_command(&cfg, name, m).await?,
    };
    println!("{}", serde_json::to_string_pretty(&data)?);
    Ok(code)
}
