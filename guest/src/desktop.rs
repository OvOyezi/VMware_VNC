use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    env, fs,
    io::{self, Read, Write},
    os::unix::fs::FileTypeExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

fn executable(name: &str) -> Option<PathBuf> {
    env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

fn is_socket(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.file_type().is_socket())
}

fn runtime_dir() -> Result<PathBuf> {
    let uid = unsafe { libc::getuid() };
    let dir = env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("/run/user/{uid}")));
    ensure!(
        dir.is_absolute() && dir.is_dir(),
        "invalid runtime directory"
    );
    Ok(dir)
}

fn xauthority() -> Result<Option<PathBuf>> {
    let Ok(root) = runtime_dir() else {
        return Ok(None);
    };
    let mut matches: Vec<PathBuf> = fs::read_dir(root)?
        .filter_map(|item| item.ok().map(|e| e.path()))
        .filter(|path| {
            path.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with(".mutter-Xwaylandauth."))
                && path.is_file()
        })
        .collect();
    matches.sort();
    Ok(matches.into_iter().next())
}

fn wayland(explicit: Option<&str>) -> Result<(PathBuf, String)> {
    let dir = runtime_dir()?;
    if let Some(name) = explicit {
        ensure!(
            !name.contains(['/', '\\']) && !name.is_empty() && is_socket(&dir.join(name)),
            "invalid Wayland socket"
        );
        return Ok((dir, name.into()));
    }
    if let Ok(env_name) = env::var("WAYLAND_DISPLAY")
        && !env_name.is_empty()
        && !env_name.contains(['/', '\\'])
        && is_socket(&dir.join(&env_name))
    {
        return Ok((dir, env_name));
    }
    let mut choices: Vec<String> = fs::read_dir(&dir)?
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            (name.starts_with("wayland-") && is_socket(&e.path())).then_some(name)
        })
        .collect();
    choices.sort();
    let first = choices
        .into_iter()
        .next()
        .context("Wayland socket is missing")?;
    Ok((dir, first))
}

struct Keeper(Option<Child>);
impl Drop for Keeper {
    fn drop(&mut self) {
        if let Some(p) = &mut self.0 {
            let _ = p.kill();
            let _ = p.wait();
        }
    }
}

fn transfer_before<T: Send + 'static>(
    deadline: Instant,
    task: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> Result<T> {
    let (tx, rx) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let _ = tx.send(task());
    });
    Ok(rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .context("clipboard transfer timed out")??)
}

fn reader_succeeded(child: &mut Child, deadline: Instant) -> Result<bool> {
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status.success());
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        thread::sleep(Duration::from_millis(5));
    }
}

pub fn prepare(text: &str, request: &Value) -> Result<&'static str> {
    let selection = request["clipboard_backend"].as_str().unwrap_or("auto");
    let display = request["display"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| env::var("DISPLAY").ok());
    let mut vars = BTreeMap::new();
    let x11_available =
        display.is_some() && (executable("xclip").is_some() || executable("xsel").is_some());
    let prefer_wayland = selection == "wayland"
        || selection == "auto" && !x11_available && request["display"].is_null();
    let (out, incoming, write_args, read_args, backend) = if prefer_wayland {
        let (dir, name) = wayland(request["wayland_display"].as_str())?;
        vars.insert("XDG_RUNTIME_DIR", dir.to_string_lossy().into_owned());
        vars.insert("WAYLAND_DISPLAY", name);
        (
            "wl-copy",
            "wl-paste",
            vec!["--foreground", "--type", "text/plain;charset=utf-8"],
            vec!["--no-newline", "--type", "text/plain;charset=utf-8"],
            "wayland",
        )
    } else {
        vars.insert("DISPLAY", display.context("X11 display is unavailable")?);
        if let Some(path) = request["xauthority"].as_str() {
            vars.insert("XAUTHORITY", path.to_owned());
        } else if request["display"].is_string() && env::var_os("XAUTHORITY").is_none() {
            if let Some(path) = xauthority()? {
                vars.insert("XAUTHORITY", path.to_string_lossy().into_owned());
            }
        }
        if executable("xclip").is_some() {
            (
                "xclip",
                "xclip",
                vec![
                    "-selection",
                    "clipboard",
                    "-in",
                    "-quiet",
                    "-target",
                    "UTF8_STRING",
                ],
                vec!["-selection", "clipboard", "-out", "-target", "UTF8_STRING"],
                "xclip",
            )
        } else {
            (
                "xsel",
                "xsel",
                vec!["--clipboard", "--input", "--nodetach"],
                vec!["--clipboard", "--output"],
                "xsel",
            )
        }
    };
    let writer = executable(out).context("clipboard writer is unavailable")?;
    let reader = executable(incoming).context("clipboard reader is unavailable")?;
    let other = if prefer_wayland {
        "DISPLAY"
    } else {
        "WAYLAND_DISPLAY"
    };
    let mut owner = Keeper(Some(
        Command::new(writer)
            .args(write_args)
            .env_remove(other)
            .envs(&vars)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?,
    ));
    let until = Instant::now() + Duration::from_secs(4);
    let mut stdin = owner
        .0
        .as_mut()
        .unwrap()
        .stdin
        .take()
        .context("missing clipboard writer pipe")?;
    let payload = text.as_bytes().to_vec();
    transfer_before(until, move || stdin.write_all(&payload))?;
    while Instant::now() < until {
        let mut probe = Keeper(Some(
            Command::new(&reader)
                .args(&read_args)
                .env_remove(other)
                .envs(&vars)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()?,
        ));
        let mut pipe = probe.0.as_mut().unwrap().stdout.take().unwrap();
        let size = text.len() + 1;
        let data = transfer_before(until, move || {
            let mut buf = Vec::new();
            pipe.by_ref()
                .take(size as u64)
                .read_to_end(&mut buf)
                .map(|_| buf)
        })?;
        let success = reader_succeeded(probe.0.as_mut().unwrap(), until)?;
        ensure!(
            owner
                .0
                .as_mut()
                .unwrap()
                .try_wait()?
                .is_none_or(|status| status.success()),
            "clipboard writer failed"
        );
        if success && data == text.as_bytes() {
            owner.0.take();
            return Ok(backend);
        }
        thread::sleep(Duration::from_millis(50));
    }
    bail!("clipboard readback did not match")
}
