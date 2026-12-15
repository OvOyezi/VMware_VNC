use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    env,
    path::{Path, PathBuf},
    time::Duration,
};
use url::Url;

pub const MAX_DURATION_SECS: f64 = 600.0;

#[derive(Clone, Debug)]
pub struct Config {
    pub timeout: Duration,
    pub budget: Duration,
    pub idle: Duration,
    pub sessions: usize,
    pub pending: usize,
    pub mode: String,
    pub encoding: String,
    pub host: String,
    pub port: u16,
    pub url: String,
    pub ca: Option<PathBuf>,
    pub profiles: Option<PathBuf>,
    pub password_env: String,
}

fn setting(key: &str, default: &str) -> String {
    env::var(key).unwrap_or_else(|_| default.to_owned())
}

pub fn seconds(value: f64, low: f64, high: f64) -> Result<Duration> {
    ensure!(
        value.is_finite() && (low..=high).contains(&value),
        "duration must be within {low}..{high} seconds"
    );
    Ok(Duration::from_secs_f64(value))
}

impl Config {
    pub fn read() -> Result<Self> {
        let profiles = match env::var_os("VNC_PROFILES_FILE") {
            Some(s) if s.is_empty() => None,
            Some(s) => Some(s.into()),
            None if cfg!(windows) => env::var_os("LOCALAPPDATA")
                .map(|p| PathBuf::from(p).join("vmware-vnc").join("profiles.toml"))
                .filter(|p| p.is_file()),
            None => None,
        };
        let c = Self {
            timeout: seconds(
                setting("VNC_TIMEOUT", "15").parse()?,
                0.001,
                MAX_DURATION_SECS,
            )?,
            budget: seconds(
                setting("VNC_ACTION_TIMEOUT", "20").parse()?,
                0.001,
                MAX_DURATION_SECS,
            )?,
            idle: seconds(setting("VNC_IDLE_TIMEOUT", "300").parse()?, 0., 86400.)?,
            sessions: setting("VNC_MAX_SESSIONS", "4").parse()?,
            pending: setting("VNC_MAX_PENDING", "16").parse()?,
            mode: setting("VNC_SCREENSHOT_MODE", "auto"),
            encoding: setting("VNC_ENCODING", "auto"),
            host: setting("VNC_HOST", ""),
            port: env::var("VNC_PORT")
                .ok()
                .filter(|s| !s.is_empty())
                .map(|s| s.parse())
                .transpose()?
                .unwrap_or(0),
            url: setting("VNC_URL", ""),
            ca: env::var_os("VNC_TLS_CA_FILE")
                .filter(|s| !s.is_empty())
                .map(Into::into),
            profiles,
            password_env: setting("VNC_PASSWORD_ENV", "VNC_PASSWORD"),
        };
        c.validate()?;
        Ok(c)
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            (1..=64).contains(&self.sessions) && (1..=256).contains(&self.pending),
            "invalid session or queue capacity"
        );
        ensure!(
            matches!(self.mode.as_str(), "auto" | "fresh" | "refresh"),
            "invalid screenshot mode"
        );
        ensure!(
            matches!(
                self.encoding.as_str(),
                "auto" | "raw" | "hextile" | "tight" | "zrle"
            ),
            "invalid encoding"
        );
        ensure!(
            self.url.is_empty() || (self.host.is_empty() && self.port == 0),
            "select either a URL or a host and port"
        );
        let key = self.password_env.as_bytes();
        ensure!(
            !key.is_empty()
                && (key[0].is_ascii_alphabetic() || key[0] == b'_')
                && key.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_'),
            "invalid VNC password environment name"
        );
        if !self.url.is_empty() {
            Endpoint::parse("", 0, &self.url)?;
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct Endpoint {
    pub kind: String,
    pub host: String,
    pub port: u16,
    pub url: Option<Url>,
}

impl Endpoint {
    pub fn parse(host: &str, port: u16, url: &str) -> Result<Self> {
        if url.is_empty() {
            ensure!(
                !host.is_empty()
                    && !host.chars().any(char::is_whitespace)
                    && !host.contains(['/', '@', '?', '#'])
                    && port != 0,
                "supply a host and a port"
            );
            return Ok(Self {
                kind: "tcp".into(),
                host: host.trim_matches(['[', ']']).into(),
                port,
                url: None,
            });
        }
        ensure!(
            host.is_empty() && port == 0,
            "URL and host/port are mutually exclusive"
        );
        let parsed = Url::parse(url).context("invalid endpoint URL")?;
        ensure!(
            parsed.username().is_empty()
                && parsed.password().is_none()
                && parsed.fragment().is_none(),
            "endpoint URL cannot contain credentials or a fragment"
        );
        let (kind, default) = match parsed.scheme() {
            "vnc" => ("tcp", 5900),
            "vnc+tls" => ("tls", 5900),
            "ws" => ("ws", 80),
            "wss" => ("wss", 443),
            _ => bail!("unsupported endpoint scheme"),
        };
        if matches!(kind, "tcp" | "tls") {
            ensure!(
                matches!(parsed.path(), "" | "/") && parsed.query().is_none(),
                "a native endpoint cannot have a path or query"
            );
        }
        let host = parsed
            .host_str()
            .context("endpoint is missing its host")?
            .trim_matches(['[', ']'])
            .to_owned();
        let port = parsed.port().unwrap_or(default);
        ensure!(port > 0, "endpoint port must be positive");
        Ok(Self {
            kind: kind.into(),
            host,
            port,
            url: Some(parsed),
        })
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub host: String,
    pub port: u16,
    pub vmx: String,
    pub guest_os: String,
    pub guest_temp_dir: String,
    pub username_env: Option<String>,
    pub password_env: Option<String>,
    pub vm_password_env: Option<String>,
    pub windows_credential_target: Option<String>,
    pub vmrun: Option<String>,
    pub display: Option<String>,
    pub xauthority: Option<String>,
    pub wayland_display: Option<String>,
    pub clipboard_backend: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfilesFile {
    version: u32,
    #[serde(default)]
    profiles: BTreeMap<String, Profile>,
}

pub fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

impl Profile {
    pub fn validate(&self) -> Result<()> {
        Endpoint::parse(&self.host, self.port, "")?;
        let single = |s: &str| !s.is_empty() && !s.contains(['\0', '\r', '\n']);
        for value in [&self.vmx, &self.guest_temp_dir] {
            ensure!(single(value), "invalid profile path");
        }
        for value in [
            &self.windows_credential_target,
            &self.vmrun,
            &self.display,
            &self.xauthority,
            &self.wayland_display,
        ]
        .into_iter()
        .flatten()
        {
            ensure!(single(value), "invalid optional profile setting");
        }
        for key in [
            &self.username_env,
            &self.password_env,
            &self.vm_password_env,
        ]
        .into_iter()
        .flatten()
        {
            let b = key.as_bytes();
            ensure!(
                !b.is_empty()
                    && (b[0].is_ascii_alphabetic() || b[0] == b'_')
                    && b.iter().all(|v| v.is_ascii_alphanumeric() || *v == b'_'),
                "invalid credential environment name"
            );
        }
        let temp = self.guest_temp_dir.replace('\\', "/");
        let parts: Vec<_> = temp.split('/').filter(|s| !s.is_empty()).collect();
        let absolute = if self.guest_os == "windows" {
            (temp.as_bytes().get(1..3) == Some(b":/") && parts.len() > 1)
                || (temp.starts_with("//") && parts.len() > 2)
        } else {
            temp.starts_with('/') && !parts.is_empty()
        };
        ensure!(
            absolute && !parts.contains(&".."),
            "guest temporary directory must be an absolute subdirectory"
        );
        ensure!(
            matches!(self.guest_os.as_str(), "windows" | "linux")
                && !self.vmx.trim().is_empty()
                && !self.guest_temp_dir.trim().is_empty(),
            "invalid guest profile"
        );
        ensure!(
            match &self.windows_credential_target {
                Some(s) =>
                    !s.is_empty() && self.username_env.is_none() && self.password_env.is_none(),
                None =>
                    self.username_env.as_ref().is_some_and(|s| !s.is_empty())
                        && self.password_env.as_ref().is_some_and(|s| !s.is_empty()),
            },
            "choose a credential target or two credential environment variables"
        );
        let backend = self.clipboard_backend.as_deref().unwrap_or("auto");
        ensure!(
            matches!(backend, "auto" | "x11" | "wayland"),
            "invalid clipboard backend"
        );
        ensure!(
            self.guest_os == "linux" || (backend == "auto" && self.wayland_display.is_none()),
            "Linux clipboard settings require a Linux guest"
        );
        Ok(())
    }
}

pub fn profiles(path: Option<&Path>) -> Result<BTreeMap<String, Profile>> {
    let Some(path) = path else {
        return Ok(BTreeMap::new());
    };
    let content = std::fs::read_to_string(path).context("cannot open the profiles file")?;
    let mut document: ProfilesFile =
        toml::from_str(content.trim_start_matches('\u{feff}')).context("invalid profiles file")?;
    ensure!(document.version == 1, "unsupported profile version");
    let base = path.parent().unwrap_or(Path::new("."));
    for (name, p) in &mut document.profiles {
        ensure!(valid_name(name), "invalid profile name");
        p.validate()?;
        let vmx = base.join(&p.vmx);
        ensure!(
            vmx.extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("vmx")),
            "profile {name} requires a .vmx path"
        );
        p.vmx = std::path::absolute(vmx)?.to_string_lossy().into_owned();
    }
    Ok(document.profiles)
}

pub fn resolve_target(
    cfg: &Config,
    all_profiles: &BTreeMap<String, Profile>,
    host: &str,
    port: u16,
    url: &str,
    profile_name: &str,
) -> Result<(Endpoint, Option<(String, Profile)>)> {
    let host = host.trim();
    let url = url.trim();
    let profile = if profile_name.is_empty() {
        None
    } else {
        ensure!(
            url.is_empty(),
            "URL cannot be combined with a guest profile"
        );
        let p = all_profiles
            .get(profile_name)
            .cloned()
            .context("unknown guest profile")?;
        ensure!(
            (host.is_empty() || host.eq_ignore_ascii_case(&p.host))
                && (port == 0 || port == p.port),
            "profile is bound to a different endpoint"
        );
        Some((profile_name.to_owned(), p))
    };
    let endpoint = if let Some((_, p)) = &profile {
        Endpoint::parse(&p.host, p.port, "")?
    } else if !url.is_empty() {
        Endpoint::parse(host, port, url)?
    } else if !host.is_empty() || port != 0 {
        Endpoint::parse(
            if host.is_empty() { &cfg.host } else { host },
            if port == 0 { cfg.port } else { port },
            "",
        )?
    } else {
        Endpoint::parse(&cfg.host, cfg.port, &cfg.url)?
    };
    let profile = if profile.is_some() || endpoint.kind != "tcp" || all_profiles.is_empty() {
        profile
    } else {
        let mut matched = all_profiles.iter().filter(|(_, p)| {
            p.host.eq_ignore_ascii_case(&endpoint.host)
                && p.port == endpoint.port
                && Path::new(&p.vmx).is_file()
        });
        match (matched.next(), matched.next()) {
            (Some((k, p)), None) => Some((k.clone(), p.clone())),
            _ => None,
        }
    };
    Ok((endpoint, profile))
}
